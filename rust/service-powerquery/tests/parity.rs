use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Cursor, Write};
use std::time::{Duration, Instant};

use arrow_array::Array;
use arrow_array::array::{Float64Array, Int64Array, StringArray, TimestampNanosecondArray};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime};
use dataviz_service_powerquery::{
    DecodeFailure, EmbeddedMDecoder, EvaluatorConfig, ExcelQueryEvaluator, Expression,
    HydrateRequest, HydrationLimits, MAX_EXACT_INTEGER, NodeKind, PROTOCOL, REDACTED, Scalar,
    SourceAst, SourceNode, SyntaxKind, convert_scalar, hydrate_powerbi_datasets,
    parse_decoder_output, parse_power_query,
};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{Map, Value, json};
use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn eval<'a>(
    inputs: &'a BTreeMap<String, Vec<u8>>,
    json_inputs: Option<&'a BTreeMap<String, Vec<u8>>>,
    shared_queries: BTreeMap<String, String>,
) -> ExcelQueryEvaluator<'a> {
    ExcelQueryEvaluator::new(
        inputs,
        json_inputs,
        EvaluatorConfig {
            deadline: Instant::now() + Duration::from_secs(10),
            max_source_bytes: 32 * 1024 * 1024,
            max_rows: 100_000,
            max_cells: 200_000,
            evaluation_time: None,
            shared_queries,
        },
    )
}

fn node_table(name: &str, columns: &[(&str, &str, &str)], expression: &str) -> SourceNode {
    let mut children: Vec<SourceNode> = columns
        .iter()
        .map(|(field, data_type, source)| {
            let mut attrs = Map::new();
            attrs.insert(
                "tmdl_data_type".to_owned(),
                Value::String((*data_type).to_owned()),
            );
            attrs.insert(
                "source_column".to_owned(),
                Value::String((*source).to_owned()),
            );
            SourceNode {
                node_id: format!("{name}-{field}"),
                kind: NodeKind::Field,
                origin_kind: "power_bi".to_owned(),
                origin_tag: "column".to_owned(),
                name: (*field).to_owned(),
                attributes: attrs,
                raw_payload: None,
                children: Vec::new(),
            }
        })
        .collect();
    let mut part_attrs = Map::new();
    part_attrs.insert("mode".to_owned(), Value::String("import".to_owned()));
    part_attrs.insert("source_kind".to_owned(), Value::String("m".to_owned()));
    part_attrs.insert("table".to_owned(), Value::String(name.to_owned()));
    part_attrs.insert(
        "source_expression".to_owned(),
        Value::String(expression.to_owned()),
    );
    children.push(SourceNode {
        node_id: format!("{name}-partition"),
        kind: NodeKind::Relationship,
        origin_kind: "power_bi".to_owned(),
        origin_tag: "partition".to_owned(),
        name: name.to_owned(),
        attributes: part_attrs,
        raw_payload: None,
        children: Vec::new(),
    });
    SourceNode {
        node_id: name.to_owned(),
        kind: NodeKind::Datasource,
        origin_kind: "power_bi".to_owned(),
        origin_tag: "table".to_owned(),
        name: name.to_owned(),
        attributes: Map::new(),
        raw_payload: None,
        children,
    }
}

fn calculated_table(
    name: &str,
    expression: &str,
    field: &str,
    source: &str,
    calculated: &[(&str, &str, &str)],
) -> SourceNode {
    let mut cols: Vec<(&str, &str, &str)> = vec![(field, "int64", field)];
    for &(item, kind, _) in calculated {
        cols.push((item, kind, item));
    }
    let mut table = node_table(name, &cols, "unused");
    table.children.pop();
    let mut payload = Map::new();
    payload.insert(
        "partitions".to_owned(),
        json!([{"mode": "import", "source": {"type": "calculated", "expression": expression}}]),
    );
    let mut raw_cols = vec![json!({
        "type": "calculatedTableColumn",
        "sourceColumn": source,
        "name": field,
        "dataType": "int64"
    })];
    for &(item, kind, formula) in calculated {
        raw_cols.push(json!({
            "type": "calculated",
            "name": item,
            "dataType": kind,
            "expression": formula
        }));
    }
    payload.insert("columns".to_owned(), Value::Array(raw_cols));
    table.raw_payload = Some(payload);
    table
}

fn document(tables: Vec<SourceNode>, embedded: bool) -> SourceAst {
    let mut attrs = Map::new();
    if embedded {
        attrs.insert("mode".to_owned(), Value::String("vertipaq".to_owned()));
    }
    SourceAst {
        schema_version: "2.0.0".to_owned(),
        origin_kind: "power_bi".to_owned(),
        root: SourceNode {
            node_id: "root".to_owned(),
            kind: NodeKind::Document,
            origin_kind: "power_bi".to_owned(),
            origin_tag: String::new(),
            name: String::new(),
            attributes: attrs,
            raw_payload: None,
            children: tables,
        },
        metadata: Map::new(),
    }
}

fn build_xlsx(value_cell_xml: &str, with_doctype: bool) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(&mut buf);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let content_types = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;
    let workbook = r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;
    let wb_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;
    let doctype = if with_doctype {
        "<!DOCTYPE x [<!ENTITY a \"b\">]>"
    } else {
        ""
    };
    let sheet = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>{doctype}
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>A</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Day</t></is></c>
      <c r="C1" t="inlineStr"><is><t>Label</t></is></c>
    </row>
    <row r="2">
      <c r="A2"><v>-1</v></c>
    </row>
    <row r="3">
      {value_cell_xml}
      <c r="B3" t="inlineStr"><is><t>2025-01-02</t></is></c>
      <c r="C3" t="inlineStr"><is><t>001</t></is></c>
    </row>
  </sheetData>
</worksheet>"#
    );

    for (name, body) in [
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", rels),
        ("xl/workbook.xml", workbook),
        ("xl/_rels/workbook.xml.rels", wb_rels),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ] {
        zip.start_file(name, opts).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    buf.into_inner()
}

fn read_parquet_batches(path: &std::path::Path) -> Vec<arrow_array::RecordBatch> {
    let file = File::open(path).unwrap();
    let reader = ParquetRecordBatchReaderBuilder::try_new(file)
        .unwrap()
        .build()
        .unwrap();
    reader.collect::<Result<Vec<_>, _>>().unwrap()
}

#[test]
fn power_query_syntax_rebuilds_tree_and_keeps_error_codes() {
    let source = r##"let Source = #table({"雪"}, {{-1.5}}), #"Last Step" = Source{0}[Unit Price] in #"Last Step""##;
    let table = Expression::new(
        SyntaxKind::Call,
        "",
        vec![
            Expression::new(SyntaxKind::Name, "#table", vec![]),
            Expression::new(
                SyntaxKind::List,
                "",
                vec![Expression::new(SyntaxKind::Text, "雪", vec![])],
            ),
            Expression::new(
                SyntaxKind::List,
                "",
                vec![Expression::new(
                    SyntaxKind::List,
                    "",
                    vec![Expression::new(SyntaxKind::Number, "-1.5", vec![])],
                )],
            ),
        ],
    );
    let selected = Expression::new(
        SyntaxKind::Select,
        "",
        vec![
            Expression::new(SyntaxKind::Name, "Source", vec![]),
            Expression::new(SyntaxKind::Number, "0", vec![]),
        ],
    );
    let expected = Expression::new(
        SyntaxKind::Let,
        "",
        vec![
            Expression::new(SyntaxKind::Binding, "Source", vec![table]),
            Expression::new(
                SyntaxKind::Binding,
                "Last Step",
                vec![Expression::new(
                    SyntaxKind::Field,
                    "Unit Price",
                    vec![selected],
                )],
            ),
            Expression::new(SyntaxKind::Name, "Last Step", vec![]),
        ],
    );
    assert_eq!(parse_power_query(source).unwrap(), expected);

    let nested = format!("{}1{}", "(".repeat(5_000), ")".repeat(5_000));
    let long_chain = format!("a{}", "&a".repeat(6_000));
    for (bad, code) in [
        ("", "m_invalid"),
        ("[a = 1, a = 2]", "m_invalid"),
        ("\"#(D800)\"", "m_invalid"),
        ("a + b", "m_unsupported"),
        (nested.as_str(), "m_budget"),
        (long_chain.as_str(), "m_budget"),
    ] {
        assert_eq!(parse_power_query(bad).unwrap_err().reason, code, "{bad}");
    }

    let oversized = "é".repeat(64 * 1024 + 1);
    assert_eq!(
        parse_power_query(&oversized).unwrap_err().reason,
        "m_budget"
    );
}

#[test]
fn scalar_coercions_match_python_reference() {
    assert_eq!(
        convert_scalar(Scalar::Bool(true), "text").unwrap(),
        Scalar::Text("true".to_owned())
    );
    assert_eq!(
        convert_scalar(Scalar::Bool(false), "text").unwrap(),
        Scalar::Text("false".to_owned())
    );
    assert_eq!(
        convert_scalar(Scalar::Float(3.0), "text").unwrap(),
        Scalar::Text("3".to_owned())
    );
    assert_eq!(
        convert_scalar(Scalar::Float(3.5), "text").unwrap(),
        Scalar::Text("3.5".to_owned())
    );
    assert_eq!(
        convert_scalar(Scalar::Int(42), "text").unwrap(),
        Scalar::Text("42".to_owned())
    );
    assert_eq!(
        convert_scalar(Scalar::Text(" 7 ".to_owned()), "int64").unwrap(),
        Scalar::Int(7)
    );
    assert_eq!(
        convert_scalar(Scalar::Text("2.5".to_owned()), "int64").unwrap(),
        Scalar::Int(2)
    );
    assert_eq!(
        convert_scalar(Scalar::Text("3.5".to_owned()), "int64").unwrap(),
        Scalar::Int(4)
    );
    assert_eq!(
        convert_scalar(Scalar::Bool(true), "int64").unwrap(),
        Scalar::Int(1)
    );
    assert_eq!(
        convert_scalar(Scalar::Bool(false), "int64").unwrap(),
        Scalar::Int(0)
    );
    assert_eq!(
        convert_scalar(Scalar::Text(" 1.25 ".to_owned()), "number").unwrap(),
        Scalar::Float(1.25)
    );
    assert_eq!(
        convert_scalar(Scalar::Bool(true), "number").unwrap(),
        Scalar::Int(1)
    );
    assert_eq!(
        convert_scalar(Scalar::Text("TRUE".to_owned()), "logical").unwrap(),
        Scalar::Bool(true)
    );
    assert_eq!(
        convert_scalar(Scalar::Text("false".to_owned()), "logical").unwrap(),
        Scalar::Bool(false)
    );
    assert_eq!(
        convert_scalar(Scalar::Int(0), "logical").unwrap(),
        Scalar::Bool(false)
    );
    assert_eq!(
        convert_scalar(Scalar::Int(2), "logical").unwrap(),
        Scalar::Bool(true)
    );
    assert_eq!(
        convert_scalar(Scalar::Text("2025-01-02".to_owned()), "date").unwrap(),
        Scalar::Date(NaiveDate::from_ymd_opt(2025, 1, 2).unwrap())
    );
    assert_eq!(
        convert_scalar(
            Scalar::Text("2025-01-02T03:04:05.123456789".to_owned()),
            "datetime"
        )
        .unwrap(),
        Scalar::DateTime(NaiveDateTime::new(
            NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
            NaiveTime::from_hms_nano_opt(3, 4, 5, 123_456_789).unwrap(),
        ))
    );
    assert_eq!(
        convert_scalar(
            Scalar::Text("2020-04-15T22:04:41.923333577Z".to_owned()),
            "datetimezone"
        )
        .unwrap(),
        Scalar::DateTimeZone(
            DateTime::parse_from_rfc3339("2020-04-15T22:04:41.923333577Z").unwrap()
        )
    );
    assert_eq!(
        convert_scalar(
            Scalar::Text("2020-04-15T22:04:41+02:00".to_owned()),
            "datetimezone"
        )
        .unwrap_err()
        .reason,
        "m_invalid"
    );
}

#[test]
fn stable_utc_order_deduplication_negative_index_and_culture_rejection() {
    let inputs = BTreeMap::new();
    let mut evaluator = eval(&inputs, None, BTreeMap::new());
    let query = r#"let Input = #table(2, {
        {"2025-01-01T00:00:00.000000002Z", "later"},
        {null, "missing"},
        {"2025-01-01T00:00:00.000000001Z", "first"},
        {"2025-01-01T00:00:00.000000001+00:00", "duplicate"}
    }),
    Typed = Table.TransformColumnTypes(Input, {{"Column1", type datetimezone}}),
    Ordered = Table.Sort(Typed, {{"Column1", Order.Ascending}}),
    Unique = Table.Distinct(Ordered, {"Column1"})
    in Table.AddIndexColumn(Unique, "index", 1, -2)"#;
    let result = evaluator.evaluate(query).unwrap();
    let tail: Vec<(Scalar, Scalar)> = result
        .rows
        .into_iter()
        .map(|row| (row[1].clone(), row[2].clone()))
        .collect();
    assert_eq!(
        tail,
        vec![
            (Scalar::Text("missing".to_owned()), Scalar::Int(1)),
            (Scalar::Text("first".to_owned()), Scalar::Int(-1)),
            (Scalar::Text("later".to_owned()), Scalar::Int(-3)),
        ]
    );

    let bad_culture =
        r#"Table.TransformColumnTypes(#table(1, {{"1"}}), {{"Column1", Int64.Type}}, "es-AR")"#;
    assert_eq!(
        evaluator.evaluate(bad_culture).unwrap_err().reason,
        "m_unsupported"
    );
}

#[test]
fn decoder_envelope_is_strict_and_preserves_exact_scalars() {
    let env = |cols: &[&str], types: &[&str], rows: Value| -> Vec<u8> {
        serde_json::to_vec(&json!({
            "protocol": PROTOCOL,
            "status": "ok",
            "table": {"columns": cols, "types": types, "rows": rows}
        }))
        .unwrap()
    };
    let cases = [
        (
            br#"{"protocol":"dataviz.embedded-m.v1","status":"budget"}"#.to_vec(),
            "m_budget",
        ),
        (
            br#"{"protocol":"dataviz.embedded-m.v1","status":"unsupported","code":"x"}"#.to_vec(),
            "decoder_protocol",
        ),
        (
            br#"{"protocol":"other","status":"ok"}"#.to_vec(),
            "decoder_protocol",
        ),
        (
            br#"{"protocol":"dataviz.embedded-m.v1","protocol":"dataviz.embedded-m.v1"}"#.to_vec(),
            "decoder_malformed_output",
        ),
        (Vec::new(), "decoder_malformed_output"),
        (env(&["A"], &["int64"], json!([[1.0]])), "decoder_malformed_output"),
        (env(&["A"], &["int64"], json!([[true]])), "decoder_protocol"),
        (
            env(&["A"], &["int64"], json!([[MAX_EXACT_INTEGER + 1]])),
            "decoder_protocol",
        ),
        (env(&["A"], &["text"], json!([[1]])), "decoder_protocol"),
        (env(&["A"], &["int64"], json!([[1, 2]])), "decoder_protocol"),
        (
            env(&["A", "A"], &["int64", "int64"], json!([])),
            "decoder_protocol",
        ),
        (env(&["A"], &["number"], json!([])), "decoder_protocol"),
        (
            br#"{"protocol":"dataviz.embedded-m.v1","status":"ok","table":{"columns":["A"],"types":["any"],"rows":[[NaN]]}}"#.to_vec(),
            "decoder_malformed_output",
        ),
    ];
    for (payload, expected_reason) in cases {
        let actual = match parse_decoder_output(&payload).unwrap_err() {
            DecodeFailure::Source(src) => src.reason,
            DecodeFailure::Decoder(dec) => dec.reason,
        };
        assert_eq!(actual, expected_reason);
    }

    let ok = env(
        &["A", "B", "C"],
        &["int64", "text", "logical"],
        json!([[-MAX_EXACT_INTEGER, "", false], [null, null, null]]),
    );
    let decoded = parse_decoder_output(&ok).unwrap();
    assert_eq!(
        decoded.rows,
        vec![
            vec![
                Scalar::Int(-MAX_EXACT_INTEGER),
                Scalar::Text(String::new()),
                Scalar::Bool(false),
            ],
            vec![Scalar::Null, Scalar::Null, Scalar::Null],
        ]
    );
}

#[test]
fn offline_workbook_and_web_bindings_enforce_authorization_and_reject_formulas_or_dtd() {
    let dir = tempdir().unwrap();
    for (function, key) in [
        ("File", "input.xlsx"),
        ("Web", "https://example.invalid/source.xlsx"),
    ] {
        let expr = format!(
            r#"let Source = Excel.Workbook({function}.Contents("{key}"), null, true),
            Sheet = Source{{[Item="Sheet", Kind="Sheet"]}}[Data],
            Headers = Table.PromoteHeaders(Sheet, [PromoteAllScalars=true]),
            Typed = Table.TransformColumnTypes(Headers, {{{{"A", Int64.Type}}, {{"Day", type date}}}})
            in Table.SelectRows(Typed, each [A] > 0)"#
        );
        let doc = document(
            vec![node_table(
                "Facts",
                &[
                    ("Amount", "int64", "A"),
                    ("Day", "datetime", "Day"),
                    ("Label", "string", "Label"),
                ],
                &expr,
            )],
            false,
        );
        let empty = BTreeMap::new();
        let denied = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &doc,
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&empty),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(
            denied.sources["Facts"].reason.as_deref(),
            Some("excel_input_not_authorized")
        );

        let mut valid_inputs = BTreeMap::new();
        valid_inputs.insert(
            key.to_owned(),
            build_xlsx(r#"<c r="A3"><v>3</v></c>"#, false),
        );
        let ok = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &doc,
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&valid_inputs),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        let ds = &ok.datasets["Facts"];
        assert_eq!(ds.row_count, 1);
        assert_eq!(ds.aliases.get("Amount").map(String::as_str), Some("A"));
        let batches = read_parquet_batches(&ds.parquet_path);
        assert_eq!(batches.len(), 1);
        assert_eq!(
            batches[0]
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            3
        );
        assert_eq!(
            batches[0]
                .column(2)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap()
                .value(0),
            "001"
        );

        let mut formula_inputs = BTreeMap::new();
        formula_inputs.insert(
            key.to_owned(),
            build_xlsx(r#"<c r="A3"><f>1+1</f><v>2</v></c>"#, false),
        );
        let rejected = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &doc,
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&formula_inputs),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(
            rejected.sources["Facts"].reason.as_deref(),
            Some("excel_cell_unsupported")
        );

        let mut dtd_inputs = BTreeMap::new();
        dtd_inputs.insert(
            key.to_owned(),
            build_xlsx(r#"<c r="A3"><v>3</v></c>"#, true),
        );
        let dtd = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &doc,
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&dtd_inputs),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(
            dtd.sources["Facts"].reason.as_deref(),
            Some("excel_input_invalid")
        );
    }
}

#[test]
fn named_json_shared_queries_and_cycles_match_python() {
    let dir = tempdir().unwrap();
    let expr = r#"let Source = Json.Document(File.Contents(LogInput)),
        Events = Table.FromList(Source[events], Splitter.SplitByNothing(), null, null, ExtraValues.Error),
        Fields = Table.ExpandRecordColumn(Events, "Column1", {"name", "start", "metrics"}, {"name", "start", "metrics"}),
        Metrics = Table.ExpandRecordColumn(Fields, "metrics", {"rowCount"}, {"rowCount"}),
        Typed = Table.TransformColumnTypes(Metrics, {{"name", type text}, {"start", type datetimezone}, {"rowCount", Int64.Type}}),
        Sorted = Table.Sort(Typed, {{"start", Order.Ascending}}),
        Named = Table.AddColumn(Sorted, "event_type", each "DAX_" & [name], type text)
        in Table.Buffer(Named)"#;
    let doc = document(
        vec![node_table(
            "Events",
            &[
                ("start", "datetime", "start"),
                ("rowCount", "int64", "rowCount"),
                ("event_type", "string", "event_type"),
            ],
            expr,
        )],
        false,
    );
    let payload = br#"{"events":[
        {"name":"Late","start":"2025-01-01T00:00:02Z","metrics":null},
        {"name":"Early","start":"2025-01-01T00:00:01+00:00","metrics":{"rowCount":7}}
    ]}"#;
    let mut wrong_key = BTreeMap::new();
    wrong_key.insert("loginput".to_owned(), payload.to_vec());
    let denied = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &doc,
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: Some(&wrong_key),
        evaluation_time: None,
    })
    .unwrap();
    assert_eq!(
        denied.sources["Events"].reason.as_deref(),
        Some("json_input_not_authorized")
    );

    let mut good_key = BTreeMap::new();
    good_key.insert("LogInput".to_owned(), payload.to_vec());
    let refreshed = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &doc,
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: Some(&good_key),
        evaluation_time: None,
    })
    .unwrap();
    let batches = read_parquet_batches(&refreshed.datasets["Events"].parquet_path);
    assert_eq!(
        batches[0]
            .column(2)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap()
            .value(0),
        "DAX_Early"
    );
    assert_eq!(
        batches[0]
            .column(2)
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap()
            .value(1),
        "DAX_Late"
    );
}

#[test]
fn embedded_related_columns_follow_unique_keys_in_either_table_order() {
    let mut link = node_table("Link", &[], "");
    link.children.clear();
    link.kind = NodeKind::Relationship;
    link.origin_tag = "relationship".into();
    link.attributes = json!({"is_active":true,"cardinality":"many_to_one","from_table":"Sales",
        "from_columns":["ProductId"],"to_table":"Products","to_columns":["Id"]})
    .as_object()
    .unwrap()
    .clone();
    let mut facts = node_table(
        "Sales",
        &[
            ("ProductId", "int64", "A"),
            ("Price", "int64", "Price"),
            ("Missing", "int64", "Missing"),
        ],
        r#"Table.TransformColumnTypes(#table({"A"}, {{1}, {2}}), {{"A", Int64.Type}})"#,
    );
    for (column, formula) in facts.children[1..3]
        .iter_mut()
        .zip(["RELATED(Products[Price])", "RELATED(Products[Absent])"])
    {
        column.origin_tag = "calculated_column".into();
        column.kind = NodeKind::Calculation;
        column
            .attributes
            .insert("expression".into(), formula.into());
    }
    let dimension = node_table(
        "Products",
        &[("Id", "int64", "Id"), ("Price", "int64", "Price")],
        r#"Table.TransformColumnTypes(#table({"Id","Price"}, {{2, 40}, {1, 10}}), {{"Id", Int64.Type},{"Price", Int64.Type}})"#,
    );
    let dir = tempdir().unwrap();
    let res = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &document(vec![facts, dimension, link.clone()], false),
        output_dir: dir.path(),
        decoder: Some(&EmbeddedMDecoder::in_process()),
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    let batches = read_parquet_batches(&res.datasets["Sales"].parquet_path);
    assert!(batches[0].column_by_name("Missing").is_none());
    let prices = batches[0]
        .column_by_name("Price")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(prices.iter().collect::<Vec<_>>(), [Some(10), Some(40)]);
    let sales = calculated_table(
        "Sales",
        "GENERATESERIES(1,3)",
        "ProductId",
        "[Value]",
        &[
            ("RelatedPrice", "int64", "RELATED('Products'[Price])"),
            ("Taxed", "int64", "[LookupPrice] + 1"),
            (
                "LookupPrice",
                "int64",
                "LOOKUPVALUE(Products[Price], Products[Id], Sales[ProductId])",
            ),
        ],
    );
    let products = calculated_table(
        "Products",
        "GENERATESERIES(2,3)",
        "Id",
        "[Value]",
        &[("Price", "int64", "[Id] * 10")],
    );
    for reverse in [false, true] {
        let dir = tempdir().unwrap();
        let mut tables = vec![sales.clone(), products.clone(), link.clone()];
        if reverse {
            tables.reverse();
        }
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &document(tables, true),
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&BTreeMap::new()),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(res.sources["Sales"].reason, None);
        let batches = read_parquet_batches(&res.datasets["Sales"].parquet_path);
        assert_eq!(
            batches[0]
                .column(2)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(2),
            31
        );
        for index in [1, 3] {
            let values = batches[0]
                .column(index)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap();
            assert_eq!(
                values.iter().collect::<Vec<_>>(),
                [None, Some(20), Some(30)]
            );
        }
    }
    for case in [
        "inactive",
        "ambiguous",
        "reverse",
        "secured",
        "duplicate",
        "wrong_key",
    ] {
        let mut tables = vec![sales.clone(), products.clone(), link.clone()];
        match case {
            "inactive" => {
                tables[2]
                    .attributes
                    .insert("is_active".into(), false.into());
            }
            "ambiguous" => tables.push(link.clone()),
            "reverse" => {
                tables[2]
                    .attributes
                    .insert("cardinality".into(), "one_to_many".into());
            }
            "secured" => {
                let mut role = link.clone();
                role.origin_tag = "security_role".into();
                tables.push(role);
            }
            "duplicate" => {
                tables[1] = calculated_table(
                    "Products",
                    "{2,2}",
                    "Id",
                    "[Value]",
                    &[("Price", "int64", "[Id] * 10")],
                )
            }
            _ => {
                tables[2]
                    .attributes
                    .insert("to_columns".into(), json!(["Price"]));
            }
        }
        let dir = tempdir().unwrap();
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &document(tables, true),
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&BTreeMap::new()),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(
            res.sources["Sales"].reason.as_deref(),
            Some("calculation_relationship_unsupported"),
            "{case}"
        );
        assert!(!res.datasets.contains_key("Sales"));
    }
}

fn relationship_node(
    name: &str,
    from_table: &str,
    from_column: &str,
    to_table: &str,
    to_column: &str,
) -> SourceNode {
    let mut link = node_table(name, &[], "");
    link.children.clear();
    link.kind = NodeKind::Relationship;
    link.origin_tag = "relationship".into();
    link.attributes = json!({
        "is_active": true,
        "cardinality": "many_to_one",
        "from_table": from_table,
        "from_columns": [from_column],
        "to_table": to_table,
        "to_columns": [to_column],
    })
    .as_object()
    .unwrap()
    .clone();
    link
}

fn lookup_departments() -> SourceNode {
    calculated_table(
        "Departments",
        "{10,20}",
        "Id",
        "[Value]",
        &[("Score", "int64", "[Id] * 3")],
    )
}

#[test]
fn lookup_chains_respect_budgets_and_refuse_ambiguous_or_secured_targets() {
    let empty = BTreeMap::new();
    let departments = lookup_departments();
    let categories = calculated_table(
        "Categories",
        "{10,20}",
        "Id",
        "[Value]",
        &[("DeptScore", "int64", "RELATED(Departments[Score])")],
    );
    let products = calculated_table(
        "Products",
        "{10,20}",
        "Id",
        "[Value]",
        &[(
            "CatScore",
            "int64",
            "LOOKUPVALUE(Categories[DeptScore], Categories[Id], Products[Id])",
        )],
    );
    let sales = calculated_table(
        "Sales",
        "GENERATESERIES(10,30,10)",
        "ProductId",
        "[Value]",
        &[
            ("FinalScore", "int64", "RELATED(Products[CatScore])"),
            ("Adjusted", "int64", "[FinalScore] + 1"),
        ],
    );
    let link_sales_products = relationship_node("L1", "Sales", "ProductId", "Products", "Id");
    let link_products_categories = relationship_node("L2", "Products", "Id", "Categories", "Id");
    let link_categories_departments =
        relationship_node("L3", "Categories", "Id", "Departments", "Id");

    for order in [
        vec![
            sales.clone(),
            products.clone(),
            categories.clone(),
            departments.clone(),
        ],
        vec![
            products.clone(),
            sales.clone(),
            departments.clone(),
            categories.clone(),
        ],
    ] {
        let mut nodes = order;
        nodes.extend([
            link_sales_products.clone(),
            link_products_categories.clone(),
            link_categories_departments.clone(),
        ]);
        let dir = tempdir().unwrap();
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &document(nodes, true),
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits {
                max_decoder_calls: 9,
                ..HydrationLimits::default()
            },
            excel_inputs: Some(&empty),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(res.sources["Sales"].reason, None);
        let batches = read_parquet_batches(&res.datasets["Sales"].parquet_path);
        let final_scores = batches[0]
            .column_by_name("FinalScore")
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        assert_eq!(
            final_scores.iter().collect::<Vec<_>>(),
            [Some(30), Some(60), None]
        );
        let adjusted = batches[0]
            .column_by_name("Adjusted")
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        assert_eq!(adjusted.value(0), 31);
        assert_eq!(adjusted.value(1), 61);
    }

    for (budget, expected_products, expected_sales) in [
        (8, None, Some("hydration_budget")),
        (7, None, Some("hydration_budget")),
        (5, Some("hydration_budget"), Some("hydration_budget")),
    ] {
        let dir = tempdir().unwrap();
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &document(
                vec![
                    sales.clone(),
                    products.clone(),
                    categories.clone(),
                    departments.clone(),
                    link_sales_products.clone(),
                    link_products_categories.clone(),
                    link_categories_departments.clone(),
                ],
                true,
            ),
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits {
                max_decoder_calls: budget,
                ..HydrationLimits::default()
            },
            excel_inputs: Some(&empty),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(res.sources["Products"].reason.as_deref(), expected_products);
        assert_eq!(res.sources["Sales"].reason.as_deref(), expected_sales);
        assert!(!res.datasets.contains_key("Sales"));
    }

    for case in [
        "secured",
        "duplicate_leaf",
        "ambiguous_hop",
        "duplicate_table",
    ] {
        let mut nodes = vec![
            sales.clone(),
            products.clone(),
            categories.clone(),
            departments.clone(),
            link_sales_products.clone(),
            link_products_categories.clone(),
            link_categories_departments.clone(),
        ];
        match case {
            "secured" => {
                let mut role = link_sales_products.clone();
                role.origin_tag = "security_role".into();
                nodes.push(role);
            }
            "duplicate_leaf" => {
                nodes[3] = calculated_table(
                    "Departments",
                    "{10,10}",
                    "Id",
                    "[Value]",
                    &[("Score", "int64", "[Id] * 3")],
                );
            }
            "ambiguous_hop" => nodes.push(link_products_categories.clone()),
            _ => nodes.push(products.clone()),
        }
        let dir = tempdir().unwrap();
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &document(nodes, true),
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&empty),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        match case {
            "secured" => {
                for table in ["Categories", "Products", "Sales"] {
                    assert_eq!(
                        res.sources[table].reason.as_deref(),
                        Some("calculation_relationship_unsupported"),
                        "{case}:{table}"
                    );
                    assert!(!res.datasets.contains_key(table));
                }
            }
            "duplicate_leaf" => {
                assert_eq!(
                    res.sources["Categories"].reason.as_deref(),
                    Some("calculation_relationship_unsupported")
                );
                assert_eq!(
                    res.sources["Sales"].reason.as_deref(),
                    Some("calculation_dependency_missing")
                );
                assert!(!res.datasets.contains_key("Sales"));
            }
            "ambiguous_hop" => {
                assert_eq!(
                    res.sources["Products"].reason.as_deref(),
                    Some("calculation_relationship_unsupported")
                );
                assert_eq!(
                    res.sources["Sales"].reason.as_deref(),
                    Some("calculation_dependency_missing")
                );
                assert!(!res.datasets.contains_key("Sales"));
            }
            _ => {
                assert_eq!(
                    res.sources["Products"].reason.as_deref(),
                    Some("table_identity_conflict")
                );
                assert_eq!(
                    res.sources["Sales"].reason.as_deref(),
                    Some("calculation_relationship_unsupported")
                );
                assert!(!res.datasets.contains_key("Products"));
                assert!(!res.datasets.contains_key("Sales"));
            }
        }
    }
}

#[test]
fn m_lookup_chains_require_unrestricted_targets() {
    let decoder = EmbeddedMDecoder::in_process();
    let departments = lookup_departments();
    let link_sales_products = relationship_node("L1", "Sales", "ProductId", "Products", "Id");
    let mut m_categories = node_table(
        "Categories",
        &[
            ("Id", "int64", "Id"),
            ("DeptId", "int64", "DeptId"),
            ("DeptScore", "int64", "DeptScore"),
        ],
        r#"Table.TransformColumnTypes(#table({"Id","DeptId"}, {{1, 10}, {2, 20}}), {{"Id", Int64.Type},{"DeptId", Int64.Type}})"#,
    );
    m_categories.children[2].origin_tag = "calculated_column".into();
    m_categories.children[2].kind = NodeKind::Calculation;
    m_categories.children[2]
        .attributes
        .insert("expression".into(), "RELATED(Departments[Score])".into());

    let mut m_products = node_table(
        "Products",
        &[
            ("Id", "int64", "Id"),
            ("CatId", "int64", "CatId"),
            ("CatScore", "int64", "CatScore"),
        ],
        r#"Table.TransformColumnTypes(#table({"Id","CatId"}, {{100, 2}, {200, 1}}), {{"Id", Int64.Type},{"CatId", Int64.Type}})"#,
    );
    m_products.children[2].origin_tag = "calculated_column".into();
    m_products.children[2].kind = NodeKind::Calculation;
    m_products.children[2].attributes.insert(
        "expression".into(),
        "LOOKUPVALUE(Categories[DeptScore], Categories[Id], Products[CatId])".into(),
    );

    let mut m_sales = node_table(
        "Sales",
        &[
            ("ProductId", "int64", "P"),
            ("FinalScore", "int64", "FinalScore"),
        ],
        r#"Table.TransformColumnTypes(#table({"P"}, {{100}, {200}, {999}}), {{"P", Int64.Type}})"#,
    );
    m_sales.children[1].origin_tag = "calculated_column".into();
    m_sales.children[1].kind = NodeKind::Calculation;
    m_sales.children[1]
        .attributes
        .insert("expression".into(), "RELATED(Products[CatScore])".into());

    let m_links = vec![
        relationship_node("ML1", "Sales", "ProductId", "Products", "Id"),
        relationship_node("ML2", "Products", "CatId", "Categories", "Id"),
        relationship_node("ML3", "Categories", "DeptId", "Departments", "Id"),
    ];
    let dir = tempdir().unwrap();
    let mut non_embedded_nodes = vec![
        m_sales.clone(),
        m_products.clone(),
        m_categories.clone(),
        departments.clone(),
    ];
    non_embedded_nodes.extend(m_links.clone());
    let non_embedded = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &document(non_embedded_nodes, false),
        output_dir: dir.path(),
        decoder: Some(&decoder),
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    let batches = read_parquet_batches(&non_embedded.datasets["Sales"].parquet_path);
    let derived = batches[0]
        .column_by_name("FinalScore")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(
        derived.iter().collect::<Vec<_>>(),
        [Some(60), Some(30), None]
    );

    let mut secured_non_embedded = vec![m_sales, m_products, m_categories, departments.clone()];
    secured_non_embedded.extend(m_links);
    let mut role = link_sales_products.clone();
    role.origin_tag = "security_role".into();
    secured_non_embedded.push(role);
    let dir = tempdir().unwrap();
    let secured_res = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &document(secured_non_embedded, false),
        output_dir: dir.path(),
        decoder: Some(&decoder),
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    let secured_batches = read_parquet_batches(&secured_res.datasets["Sales"].parquet_path);
    assert!(secured_batches[0].column_by_name("FinalScore").is_none());
}

#[test]
fn calculated_lookup_target_waits_for_its_m_source() {
    let decoder = EmbeddedMDecoder::in_process();
    let empty = BTreeMap::new();
    let link_sales_products = relationship_node("L1", "Sales", "ProductId", "Products", "Id");
    let base_m = node_table(
        "Base",
        &[("Id", "int64", "Id")],
        r#"Table.TransformColumnTypes(#table({"Id"}, {{1}, {2}, {3}}), {{"Id", Int64.Type}})"#,
    );
    let mid_calc = calculated_table(
        "Products",
        r#"SELECTCOLUMNS(FILTER(VALUES(Base),[Id]=2),"Key",[Id])"#,
        "Id",
        "[Key]",
        &[("Price", "int64", "[Id] * 10")],
    );
    let mut top_m = node_table(
        "Sales",
        &[
            ("ProductId", "int64", "A"),
            ("Price", "int64", "Price"),
            ("Total", "int64", "Total"),
        ],
        r#"Table.TransformColumnTypes(#table({"A"}, {{1}, {2}}), {{"A", Int64.Type}})"#,
    );
    let mut top_payload = Map::new();
    top_payload.insert(
        "columns".to_owned(),
        json!([
            {"type": "calculated", "name": "Price", "dataType": "int64", "expression": "RELATED(Products[Price])"},
            {"type": "calculated", "name": "Total", "dataType": "int64", "expression": "[Price] + 5"}
        ]),
    );
    top_m.raw_payload = Some(top_payload);
    let dir = tempdir().unwrap();
    let mixed_chain = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &document(
            vec![top_m, mid_calc, base_m, link_sales_products.clone()],
            true,
        ),
        output_dir: dir.path(),
        decoder: Some(&decoder),
        limits: HydrationLimits::default(),
        excel_inputs: Some(&empty),
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert_eq!(mixed_chain.sources["Sales"].reason, None);
    let mixed_batches = read_parquet_batches(&mixed_chain.datasets["Sales"].parquet_path);
    let mixed_prices = mixed_batches[0]
        .column_by_name("Price")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(mixed_prices.iter().collect::<Vec<_>>(), [None, Some(20)]);
    let mixed_totals = mixed_batches[0]
        .column_by_name("Total")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(mixed_totals.value(1), 25);
}

#[test]
fn lookup_chain_alternates_between_m_and_calculated_tables() {
    let decoder = EmbeddedMDecoder::in_process();
    let empty = BTreeMap::new();
    let departments = lookup_departments();
    let mut alt_categories = node_table(
        "Categories",
        &[
            ("Id", "int64", "Id"),
            ("DeptId", "int64", "DeptId"),
            ("DeptScore", "int64", "DeptScore"),
        ],
        r#"Table.TransformColumnTypes(#table({"Id","DeptId"}, {{1, 10}, {2, 20}}), {{"Id", Int64.Type},{"DeptId", Int64.Type}})"#,
    );
    let mut alt_cat_payload = Map::new();
    alt_cat_payload.insert(
        "columns".to_owned(),
        json!([
            {"type": "calculated", "name": "DeptScore", "dataType": "int64", "expression": "RELATED(Departments[Score])"}
        ]),
    );
    alt_categories.raw_payload = Some(alt_cat_payload);
    let alt_products = calculated_table(
        "Products",
        "{1,2}",
        "Id",
        "[Value]",
        &[(
            "CatScore",
            "int64",
            "LOOKUPVALUE(Categories[DeptScore], Categories[Id], Products[Id])",
        )],
    );
    let mut alt_sales = node_table(
        "Sales",
        &[
            ("ProductId", "int64", "P"),
            ("FinalScore", "int64", "FinalScore"),
        ],
        r#"Table.TransformColumnTypes(#table({"P"}, {{2}, {1}, {9}}), {{"P", Int64.Type}})"#,
    );
    let mut alt_sales_payload = Map::new();
    alt_sales_payload.insert(
        "columns".to_owned(),
        json!([
            {"type": "calculated", "name": "FinalScore", "dataType": "int64", "expression": "RELATED(Products[CatScore])"}
        ]),
    );
    alt_sales.raw_payload = Some(alt_sales_payload);
    let dir = tempdir().unwrap();
    let alt_res = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &document(
            vec![
                alt_sales,
                alt_products,
                alt_categories,
                departments.clone(),
                relationship_node("AL1", "Sales", "ProductId", "Products", "Id"),
                relationship_node("AL2", "Products", "Id", "Categories", "Id"),
                relationship_node("AL3", "Categories", "DeptId", "Departments", "Id"),
            ],
            true,
        ),
        output_dir: dir.path(),
        decoder: Some(&decoder),
        limits: HydrationLimits::default(),
        excel_inputs: Some(&empty),
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert_eq!(alt_res.sources["Sales"].reason, None);
    let alt_batches = read_parquet_batches(&alt_res.datasets["Sales"].parquet_path);
    let alt_scores = alt_batches[0]
        .column_by_name("FinalScore")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(
        alt_scores.iter().collect::<Vec<_>>(),
        [Some(60), Some(30), None]
    );
}

#[test]
fn lookup_key_can_be_derived_by_another_lookup_in_either_order() {
    let empty = BTreeMap::new();
    let departments = lookup_departments();
    let intra_products = calculated_table(
        "Products",
        "{1,2}",
        "Id",
        "[Value]",
        &[("DeptId", "int64", "[Id] * 10")],
    );
    for columns in [
        &[
            ("DeptId", "int64", "RELATED(Products[DeptId])"),
            (
                "DeptScore",
                "int64",
                "LOOKUPVALUE(Departments[Score], Departments[Id], Sales[DeptId])",
            ),
            ("PlusOne", "int64", "[DeptScore] + 1"),
        ][..],
        &[
            (
                "DeptScore",
                "int64",
                "LOOKUPVALUE(Departments[Score], Departments[Id], Sales[DeptId])",
            ),
            ("DeptId", "int64", "RELATED(Products[DeptId])"),
            ("PlusOne", "int64", "[DeptScore] + 1"),
        ][..],
    ] {
        let intra_sales = calculated_table(
            "Sales",
            "GENERATESERIES(1,3)",
            "ProductId",
            "[Value]",
            columns,
        );
        let dir = tempdir().unwrap();
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &document(
                vec![
                    intra_sales,
                    intra_products.clone(),
                    departments.clone(),
                    relationship_node("IL1", "Sales", "ProductId", "Products", "Id"),
                    relationship_node("IL2", "Sales", "DeptId", "Departments", "Id"),
                ],
                true,
            ),
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&empty),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(res.sources["Sales"].reason, None);
        let batches = read_parquet_batches(&res.datasets["Sales"].parquet_path);
        let scores = batches[0]
            .column_by_name("DeptScore")
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        assert_eq!(
            scores.iter().collect::<Vec<_>>(),
            [Some(30), Some(60), None]
        );
        let plus = batches[0]
            .column_by_name("PlusOne")
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap();
        assert_eq!(plus.value(0), 31);
        assert_eq!(plus.value(1), 61);
    }
}

#[test]
fn lookup_cycle_preserves_independent_tables() {
    let empty = BTreeMap::new();
    let loop_a = calculated_table(
        "LoopA",
        "{1,2}",
        "Id",
        "[Value]",
        &[("FromB", "int64", "RELATED(LoopB[FromA])")],
    );
    let loop_b = calculated_table(
        "LoopB",
        "{1,2}",
        "Id",
        "[Value]",
        &[("FromA", "int64", "RELATED(LoopA[FromB])")],
    );
    let keep = calculated_table("Keep", "GENERATESERIES(1,2)", "Id", "[Value]", &[]);
    let dir = tempdir().unwrap();
    let cyclic = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &document(
            vec![
                loop_a,
                loop_b,
                keep,
                relationship_node("CL1", "LoopA", "Id", "LoopB", "Id"),
                relationship_node("CL2", "LoopB", "Id", "LoopA", "Id"),
            ],
            true,
        ),
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits::default(),
        excel_inputs: Some(&empty),
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert_eq!(cyclic.sources["Keep"].reason, None);
    assert_eq!(cyclic.datasets["Keep"].row_count, 2);
    assert_eq!(
        cyclic.sources["LoopA"].reason.as_deref(),
        Some("calculation_dependency_missing")
    );
    assert_eq!(
        cyclic.sources["LoopB"].reason.as_deref(),
        Some("calculation_dependency_missing")
    );
    assert!(!cyclic.datasets.contains_key("LoopA"));
    assert!(!cyclic.datasets.contains_key("LoopB"));
}

#[test]
fn embedded_series_chaining_failure_reasons_and_event_calculations() {
    let dir = tempdir().unwrap();
    let empty = BTreeMap::new();
    let chained = document(
        vec![
            calculated_table("Scale", "GENERATESERIES(1,3)", "Offset", "[Value]", &[]),
            calculated_table(
                "Copy",
                r#"SELECTCOLUMNS(FILTER(VALUES(Scale),[Offset]=2),"a]b",[Offset])"#,
                "Kept",
                "[a]]b]",
                &[("Next", "int64", "[Kept] + 1")],
            ),
        ],
        true,
    );
    let ok = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &chained,
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits {
            max_decoder_calls: 3,
            ..HydrationLimits::default()
        },
        excel_inputs: Some(&empty),
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert_eq!(ok.sources["Copy"].reason, None);
    let copy_batches = read_parquet_batches(&ok.datasets["Copy"].parquet_path);
    assert_eq!(
        copy_batches[0]
            .column(0)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        2
    );
    assert_eq!(
        copy_batches[0]
            .column(1)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        3
    );

    let limited = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &chained,
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits {
            max_decoder_calls: 2,
            ..HydrationLimits::default()
        },
        excel_inputs: Some(&empty),
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert_eq!(
        limited.sources["Copy"].reason.as_deref(),
        Some("hydration_budget")
    );

    let redacted_expr = format!("\"{REDACTED}\"");
    for (expression, source, calculated, reason) in [
        ("{1}", "Value", &[][..], "source_column_missing"),
        ("{1}", "[]", &[][..], "field_identity_conflict"),
        (
            "{1}",
            "[Value]",
            &[("offset", "int64", "1")][..],
            "field_identity_conflict",
        ),
        (
            "{1}",
            "[Value]",
            &[("Unit", "decimal", "1")][..],
            "column_type_unsupported",
        ),
        (
            "{1}",
            "[Value]",
            &[("Unit", "int64", redacted_expr.as_str())][..],
            "calculation_invalid",
        ),
        (
            "{1",
            "[Value]",
            &[("Unit", "decimal", "1")][..],
            "calculation_unsupported",
        ),
        (
            r#"ROW("Value",1)"#,
            "[Value]",
            &[][..],
            "calculation_unsupported",
        ),
        (
            "VALUES(Absent[Value])",
            "[Value]",
            &[][..],
            "calculation_dependency_missing",
        ),
        (
            r#"ADDCOLUMNS(VALUES(Scale[Offset]),"N",1)"#,
            "[Value]",
            &[][..],
            "calculation_relationship_unsupported",
        ),
    ] {
        let doc = document(
            vec![
                calculated_table("Scale", "GENERATESERIES(1,3)", "Offset", "[Value]", &[]),
                calculated_table("Derived", expression, "Offset", source, calculated),
            ],
            true,
        );
        let res = hydrate_powerbi_datasets(&HydrateRequest {
            source_ast: &doc,
            output_dir: dir.path(),
            decoder: None,
            limits: HydrationLimits::default(),
            excel_inputs: Some(&empty),
            json_inputs: None,
            evaluation_time: None,
        })
        .unwrap();
        assert_eq!(
            res.sources["Derived"].reason.as_deref(),
            Some(reason),
            "{expression}"
        );
    }

    let event_query = r#"Table.AddColumn(let Source = Json.Document(File.Contents(Log)),
        Events = Table.FromList(Source[events], Splitter.SplitByNothing(), null, null, ExtraValues.Error),
        Fields = Table.ExpandRecordColumn(Events, "Column1", {"start"}, {"start"})
        in Table.TransformColumnTypes(Fields, {{"start", type datetimezone}}), "id", each "A", type text)"#;
    let mut session_table = node_table(
        "Sessions",
        &[
            ("start", "dateTime", "start"),
            ("Ms", "double", "Ms"),
            ("Rank", "int64", "Rank"),
            ("id", "string", "id"),
        ],
        event_query,
    );
    let mut payload = Map::new();
    payload.insert(
        "columns".to_owned(),
        json!([
            {"type": "calculated", "name": "Ms", "dataType": "double", "expression": "[start] * 86400000"},
            {"type": "calculated", "name": "Rank", "dataType": "int64", "expression": "RANKX(Sessions, [Ms] & [id], [Ms] & [id], ASC, Dense)"}
        ]),
    );
    session_table.raw_payload = Some(payload);
    let event_doc = document(vec![session_table], true);
    let mut log_inputs = BTreeMap::new();
    log_inputs.insert(
        "Log".to_owned(),
        br#"{"events":[{"start":"2020-04-15T22:04:41.923333577Z"}]}"#.to_vec(),
    );
    let event_res = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &event_doc,
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: Some(&log_inputs),
        evaluation_time: None,
    })
    .unwrap();
    let batches = read_parquet_batches(&event_res.datasets["Sessions"].parquet_path);
    let start_ns = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<TimestampNanosecondArray>()
        .unwrap()
        .value(0);
    let expected_ns = NaiveDateTime::new(
        NaiveDate::from_ymd_opt(2020, 4, 15).unwrap(),
        NaiveTime::from_hms_nano_opt(22, 4, 41, 923_333_577).unwrap(),
    )
    .and_utc()
    .timestamp_nanos_opt()
    .unwrap();
    assert_eq!(start_ns, expected_ns);
    assert_eq!(
        batches[0]
            .column(1)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0),
        3_796_149_881_923.333_5
    );
    assert_eq!(
        batches[0]
            .column(2)
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        1
    );
}

#[test]
fn embedded_tables_align_names_types_and_nulls_before_filling() {
    let decoder = EmbeddedMDecoder::in_process();
    let query = r#"let
        A=Table.TransformColumnTypes(#table({"Key","Item"},{{1,"a"},{2,null}}),{{"Key",Int64.Type}}),
        B=Table.TransformColumnTypes(#table({"Note","Key"},{{"ok",3}}),{{"Key",Int64.Type}}),
        Both=Table.Combine({A,B}),
        Ordered=Table.ReorderColumns(Both,{"Note","Key"}),
        Filled=Table.FillUp(Table.FillDown(Ordered,{"Item"}),{"Note"})
        in Table.RenameColumns(Filled,{{"Item","Label"},{"Key","Id"}})"#;
    let (table, _) = decoder.decode(query, 30.0, 4096).unwrap();
    assert_eq!(table.columns, ["Note", "Label", "Id"]);
    assert_eq!(table.types, ["any", "any", "int64"]);
    assert_eq!(
        table.rows,
        (1..=3)
            .map(|id| vec![
                Scalar::Text("ok".into()),
                Scalar::Text("a".into()),
                Scalar::Int(id)
            ])
            .collect::<Vec<_>>()
    );
    let project = r#"let A=#table({"A","B"},{{1,2}}), B=#table({"C","B"},{{3,4}}),
        C=Table.Combine({A,B},{"B","C","A"}), D=Table.RemoveColumns(C,"B")
        in Table.SelectColumns(C,Table.ColumnNames(D))"#;
    let (table, _) = decoder.decode(project, 30.0, 4096).unwrap();
    assert_eq!(table.columns, ["C", "A"]);
    assert_eq!(
        table.rows,
        vec![
            vec![Scalar::Null, Scalar::Int(1)],
            vec![Scalar::Int(3), Scalar::Null]
        ]
    );
    for operation in [
        r#"Table.RenameColumns(A,{"A","B"})"#,
        r#"Table.RemoveColumns(A,"C")"#,
        r#"Table.ReorderColumns(A,{"B","B"})"#,
        r#"Table.FillUp(A,{"C"})"#,
        r#"Table.Combine({A,1})"#,
    ] {
        let bad = format!(r#"let A=#table({{"A","B"}},{{{{1,2}}}}) in {operation}"#);
        assert!(decoder.decode(&bad, 30.0, 4096).is_err(), "{operation}");
    }
}

#[test]
fn combined_embedded_rows_reach_the_snapshot_with_the_declared_types() {
    let dir = tempdir().unwrap();
    let decoder = EmbeddedMDecoder::in_process();
    let expression = r#"let A=#table({"Id","Team"},{{1,"North"}}), B=#table({"Id"},{{2}}),
        Both=Table.FillDown(Table.Combine({A,B}),{"Team"})
        in Table.TransformColumnTypes(Both,{{"Id",Int64.Type},{"Team",type text}})"#;
    let ast = document(
        vec![node_table(
            "Orders",
            &[("Id", "int64", "Id"), ("Team", "string", "Team")],
            expression,
        )],
        false,
    );
    let result = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &ast,
        output_dir: dir.path(),
        decoder: Some(&decoder),
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    let data = &result.datasets["Orders"];
    assert_eq!(data.row_count, 2);
    let rows = read_parquet_batches(&data.parquet_path);
    let ids = rows[0]
        .column_by_name("Id")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    let teams = rows[0]
        .column_by_name("Team")
        .unwrap()
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(ids.iter().collect::<Vec<_>>(), [Some(1), Some(2)]);
    assert_eq!(
        teams.iter().collect::<Vec<_>>(),
        [Some("North"), Some("North")]
    );
}

#[test]
fn embedded_m_decoder_round_trips_enter_data_and_budgets() {
    let dir = tempdir().unwrap();
    let decoder = EmbeddedMDecoder::in_process();
    let query = r#"let
    Source = Table.FromRows(Json.Document(Binary.Decompress(Binary.FromText("i45WsjQwMDe0tDQyNTE3MbC0NFLSUXo5e5VSrE60ki4WucQYpSSl2FgA", BinaryEncoding.Base64), Compression.Deflate)), let cellType = ((type nullable text) meta [Serialized.Text = true]) in type table [#"Order ID" = cellType, #"Label" = cellType]),
    #"Changed Type" = Table.TransformColumnTypes(Source, {{"Order ID", Int64.Type}, {"Label", type text}})
in
    #"Changed Type""#;
    let (decoded, _) = decoder.decode(query, 30.0, 4096).unwrap();
    assert_eq!(decoded.columns, vec!["Order ID", "Label"]);
    assert_eq!(decoded.types, vec!["int64", "text"]);
    assert_eq!(
        decoded.rows,
        vec![
            vec![
                Scalar::Int(9_007_199_254_740_992),
                Scalar::Text("雪".to_owned())
            ],
            vec![
                Scalar::Int(-9_007_199_254_740_992),
                Scalar::Text("a\"b".to_owned())
            ],
        ]
    );

    let by_column = r#"Table.FromColumns(Json.Document("[[1,null],[""x"",""y""]]"), {"A", "B"})"#;
    let (decoded, _) = decoder.decode(by_column, 30.0, 4096).unwrap();
    assert_eq!(decoded.columns, vec!["A", "B"]);
    assert_eq!(
        decoded.rows,
        vec![
            vec![Scalar::Int(1), Scalar::Text("x".to_owned())],
            vec![Scalar::Null, Scalar::Text("y".to_owned())],
        ]
    );
    let uneven = by_column.replace("1,null", "1");
    assert!(decoder.decode(&uneven, 30.0, 4096).is_err());

    let two_rows = r#"Table.TransformColumnTypes(#table({"A", "B"}, {{1, "x"}, {2, "y"}}), {{"A", Int64.Type}, {"B", type text}})"#;
    let doc = document(
        vec![
            node_table("First", &[("A", "int64", "A")], two_rows),
            node_table("Second", &[("A", "int64", "A")], two_rows),
        ],
        false,
    );
    let by_rows = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &doc,
        output_dir: dir.path(),
        decoder: Some(&decoder),
        limits: HydrationLimits {
            max_rows: 3,
            ..HydrationLimits::default()
        },
        excel_inputs: None,
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert!(by_rows.datasets.contains_key("First"));
    assert_eq!(
        by_rows.sources["Second"].reason.as_deref(),
        Some("hydration_budget")
    );
    let unconfigured = hydrate_powerbi_datasets(&HydrateRequest {
        source_ast: &doc,
        output_dir: dir.path(),
        decoder: None,
        limits: HydrationLimits::default(),
        excel_inputs: None,
        json_inputs: None,
        evaluation_time: None,
    })
    .unwrap();
    assert!(unconfigured.datasets.is_empty());
    assert_eq!(
        unconfigured.sources["First"].reason.as_deref(),
        Some("decoder_not_configured")
    );
}
