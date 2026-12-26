use dataviz_twbx_extractor::{PROTOCOL, run};
use serde_json::{Value, json};

fn call(payload: Value) -> Value {
    let raw = run(payload.to_string().as_bytes());
    serde_json::from_slice(&raw).expect("valid json response")
}

fn entry(name: &str, size: u64, compressed: u64) -> Value {
    json!({"filename": name, "external_attr": 0, "file_size": size, "compress_size": compressed, "is_dir": false})
}

fn plan_twb(entries: &[Value], overrides: Value) -> Value {
    let mut request = json!({
        "protocol": PROTOCOL,
        "op": "plan_selective_twb",
        "output_dir": "/tmp/out",
        "is_windows": true,
        "archive_size": 300_000_000u64,
        "max_archive_bytes": 524_288_000i64,
        "max_members": 10_000i64,
        "max_twb_bytes": 67_108_864i64,
        "max_file_bytes": 524_288_000i64,
        "max_total_bytes": 1_073_741_824i64,
        "max_ratio": 100.0,
        "max_ratio_text": "100",
        "entries": entries,
    });
    if let (Some(target), Value::Object(fields)) = (request.as_object_mut(), overrides) {
        target.extend(fields);
    }
    call(request)
}

fn plan_all(entries: &[Value]) -> Value {
    call(json!({
        "protocol": PROTOCOL,
        "op": "plan_extract",
        "output_dir": "/tmp/out",
        "is_windows": true,
        "archive_size": 1000,
        "max_size_bytes": 10_000,
        "max_ratio": 100.0,
        "max_ratio_text": "100",
        "entries": entries,
    }))
}

#[track_caller]
fn assert_refused(response: &Value, message: &str) {
    assert_eq!(response["status"], "oracle_error");
    assert_eq!(response["class"], "ValueError");
    let found = response["message"].as_str().unwrap();
    assert!(found.contains(message), "{found}");
}

#[test]
fn selective_twb_skips_other_members_and_enforces_budgets() {
    let entries = [
        entry("book.twb", 1000, 200),
        entry("Data/Extracts/used.hyper", 400_000_000, 200_000_000),
        entry("Images/huge_unused.png", 900_000_000, 900_000_000),
    ];
    let twb = plan_twb(&entries, json!({}));
    assert_eq!(twb["status"], "ok");
    assert_eq!(twb["twb_index"], 0);
    assert_eq!(twb["twb_relative_path"], "book.twb");

    for (limit, message) in [
        ("max_twb_bytes", "por archivo superado. Límite: 999 bytes"),
        ("max_file_bytes", "por archivo superado. Límite: 999 bytes"),
        (
            "max_total_bytes",
            "descomprimido superado. Límite: 999 bytes",
        ),
    ] {
        assert_refused(&plan_twb(&entries, json!({limit: 999})), message);
    }
}

#[test]
fn selective_rejects_zip_bomb_and_zip_slip() {
    let bomb = [entry("book.twb", 10_000_000, 1000)];
    assert_refused(&plan_twb(&bomb, json!({"max_ratio": 50.0})), "Zip Bomb");
    let slip = [
        entry("book.twb", 500, 200),
        entry("../escape.hyper", 10, 10),
    ];
    assert_refused(&plan_twb(&slip, json!({"is_windows": false})), "Zip Slip");
}

#[test]
fn the_root_workbook_wins_over_nested_and_macos_entries() {
    for (names, expected) in [
        (["Book.twb", "__MACOSX/._Book.twb"], 0),
        (["__MACOSX/._Book.twb", "Book.twb"], 1),
        (["Book.twb", "._Book.twb"], 0),
        (["Data/Book.twb", "__MACOSX/Book.twb"], 0),
        (["Book.twb", "Data/Old.twb"], 0),
        (["Data/Old.twb", "Book.twb"], 1),
        (["First.twb", "Second.twb"], 1),
    ] {
        let entries: Vec<Value> = names.iter().map(|name| entry(name, 10, 10)).collect();
        let twb = plan_twb(&entries, json!({}));
        assert_eq!(twb["twb_index"], expected, "{names:?}");
        let all = plan_all(&entries);
        assert_eq!(all["twb_relative_path"], names[expected], "{names:?}");
        assert_eq!(all["plan"].as_array().unwrap().len(), names.len());
    }
    let missing = plan_all(&[entry("__MACOSX/._Book.twb", 10, 10)]);
    assert_eq!(missing["class"], "FileNotFoundError");
}
