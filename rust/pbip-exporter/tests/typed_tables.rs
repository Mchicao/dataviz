use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use pbip_exporter::model::{Dataset, PROTOCOL};
use pbip_exporter::rows::{RowSource, Rows, TableFiles};
use pbip_exporter::{build_project, process_bytes};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

fn request() -> Value {
    json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "origin": "tableau",
        "display_name": "Typed",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{
                "name": "T",
                "fields": [
                    {"name": "n", "data_type": "decimal"},
                    {"name": "s", "data_type": "string"}
                ]
            }]
        }
    })
}

fn rows() -> Vec<Vec<Value>> {
    let numbers = [
        0.0,
        -0.0,
        0.1,
        1.0,
        1e15,
        1e16,
        1.5e16,
        1e17,
        1e21,
        1.234e300,
        1e-5,
        1e-7,
        5e-324,
        f64::MAX,
    ];
    numbers
        .iter()
        .map(|&n| vec![json!(n), json!("\u{e1} \"x\"\n")])
        .chain([
            vec![json!(i64::MIN), Value::Null],
            vec![json!(u64::MAX), Value::Null],
        ])
        .collect()
}

#[test]
fn typed_tables_export_like_the_json_protocol() {
    let mut whole = request();
    whole["datasets"] = json!({"T": {"name": "T", "columns": ["n", "s"], "rows": rows()}});
    let answer: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&whole).unwrap())).unwrap();
    assert_eq!(answer["status"], "ok", "{answer}");
    let dataset = Dataset::new(
        "T",
        vec!["n".to_owned(), "s".to_owned()],
        Rows::Held(rows()),
    );
    let files = build_project(
        &serde_json::to_vec(&request()).unwrap(),
        HashMap::from([("T".to_owned(), dataset)]),
        None,
    )
    .unwrap()
    .files;
    assert_eq!(json!(files), answer["project"]["files"]);
}

#[test]
fn typed_tables_are_validated_like_the_json_protocol() {
    let mut whole = request();
    whole["datasets"] = json!({"T": {"name": "T", "columns": ["n", "s"], "rows": [[1]]}});
    let answer: Value =
        serde_json::from_slice(&process_bytes(&serde_json::to_vec(&whole).unwrap())).unwrap();
    let dataset = Dataset::new(
        "T",
        vec!["n".to_owned(), "s".to_owned()],
        Rows::Held(vec![vec![json!(1)]]),
    );
    let refused = build_project(
        &serde_json::to_vec(&request()).unwrap(),
        HashMap::from([("T".to_owned(), dataset)]),
        None,
    )
    .unwrap_err();
    assert_eq!(answer["status"], "error");
    assert_eq!(refused, answer);
}

struct Repeated(Vec<Vec<Value>>);

impl RowSource for Repeated {
    fn row_count(&self) -> usize {
        self.0.len()
    }

    fn read(
        &self,
        wanted: Option<&[usize]>,
        each: &mut dyn FnMut(&[Value]) -> bool,
    ) -> io::Result<()> {
        for row in &self.0 {
            let cells: Vec<Value> = row
                .iter()
                .enumerate()
                .map(|(index, value)| match wanted {
                    Some(wanted) if !wanted.contains(&index) => Value::Null,
                    _ => value.clone(),
                })
                .collect();
            if !each(&cells) {
                break;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Written {
    files: Vec<(String, Vec<u8>)>,
    limit: usize,
}

impl io::Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let (_, content) = self.files.last_mut().unwrap();
        if content.len() + bytes.len() > self.limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        content.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TableFiles for Written {
    fn create(&mut self, path: &str) -> io::Result<&mut dyn io::Write> {
        self.files.push((path.to_owned(), Vec::new()));
        Ok(self)
    }
}

fn table(rows: Rows) -> HashMap<String, Dataset> {
    let columns = vec!["n".to_owned(), "s".to_owned()];
    HashMap::from([("T".to_owned(), Dataset::new("T", columns, rows))])
}

fn shown_request() -> Vec<u8> {
    let mut request = request();
    request["presentation"] = json!({"schema_version": "1.0.0", "pages": [{"page_id": "p", "name": "p", "visuals": [{
        "visual_id": "v", "intent": "table", "bindings": [{"binding_id": "b", "field_name": "s", "role": "column"}]
    }]}]});
    serde_json::to_vec(&request).unwrap()
}

#[test]
fn rows_read_in_batches_export_like_held_rows() {
    let rows: Vec<Vec<Value>> = ["Ana", "ANA", "Eva", "ana", "ANA"]
        .iter()
        .enumerate()
        .map(|(number, text)| vec![json!(number), json!(text)])
        .chain([vec![Value::Null, Value::Null]])
        .collect();
    let request = shown_request();
    let held = build_project(&request, table(Rows::Held(rows.clone())), None).unwrap();
    let mut written = Written {
        limit: 1 << 20,
        ..Written::default()
    };
    let source = Rows::Read(Arc::new(Repeated(rows.clone())));
    let read = build_project(&request, table(source), Some(&mut written)).unwrap();
    assert_eq!(read.approximations, held.approximations);
    let (tables, others): (Vec<_>, Vec<_>) = held
        .files
        .into_iter()
        .partition(|file| file.relative_path.contains("/tables/"));
    assert_eq!(read.files, others);
    let (path, content) = &written.files[0];
    assert_eq!(path, &tables[0].relative_path);
    assert_eq!(content, tables[0].content.as_bytes());
    assert!(tables[0].content.contains("__bridge_case_"));
    let mut full = Written::default();
    let refused = build_project(
        &request,
        table(Rows::Read(Arc::new(Repeated(rows)))),
        Some(&mut full),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "output_limit");
}

#[test]
fn a_large_table_is_written_in_several_literals() {
    let rows: Vec<Vec<Value>> = (0..3)
        .map(|number| vec![json!(number), json!("order ".repeat(1 << 20))])
        .collect();
    let request = serde_json::to_vec(&request()).unwrap();
    let project = build_project(&request, table(Rows::Held(rows.clone())), None).unwrap();
    let file = project
        .files
        .iter()
        .find(|file| file.relative_path.ends_with("/tables/T.tmdl"))
        .unwrap();
    let (_, rest) = file.content.split_once("\t\t\t\tParts = {\n").unwrap();
    let (parts, rest) = rest.split_once("\n\t\t\t\t},\n").unwrap();
    assert!(rest.contains("Source = Table.Combine(List.Transform(Parts, Read), {\"n\", \"s\"}),"));
    let parts: Vec<[Vec<Value>; 2]> = parts
        .split(",\n")
        .map(|part| {
            let bytes = STANDARD.decode(part.trim().trim_matches('"')).unwrap();
            serde_json::from_reader(GzDecoder::new(bytes.as_slice())).unwrap()
        })
        .collect();
    assert_eq!(parts.len(), 2);
    let read: Vec<Vec<Value>> = parts
        .into_iter()
        .flat_map(|[numbers, texts]| numbers.into_iter().zip(texts))
        .map(|(number, text)| vec![number, text])
        .collect();
    assert!(read == rows);
}
