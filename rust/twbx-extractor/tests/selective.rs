use dataviz_twbx_extractor::{PROTOCOL, run};
use serde_json::{Value, json};

fn call(payload: Value) -> Value {
    let raw = run(payload.to_string().as_bytes());
    serde_json::from_slice(&raw).expect("valid json response")
}

#[test]
fn selective_twb_and_members_skip_unreferenced_and_enforce_budgets() {
    let entries = json!([
        {"filename": "book.twb", "external_attr": 0, "file_size": 1000, "compress_size": 200, "is_dir": false},
        {"filename": "Data/Extracts/used.hyper", "external_attr": 0, "file_size": 400_000_000u64, "compress_size": 200_000_000u64, "is_dir": false},
        {"filename": "Data/Extracts/used2.hyper", "external_attr": 0, "file_size": 200_000_000u64, "compress_size": 100_000_000u64, "is_dir": false},
        {"filename": "Images/huge_unused.png", "external_attr": 0, "file_size": 900_000_000u64, "compress_size": 900_000_000u64, "is_dir": false}
    ]);

    let twb_resp = call(json!({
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
    }));
    assert_eq!(twb_resp["status"], "ok");
    assert_eq!(twb_resp["twb_index"], 0);
    assert_eq!(twb_resp["twb_relative_path"], "book.twb");

    let members_resp = call(json!({
        "protocol": PROTOCOL,
        "op": "plan_selective_members",
        "output_dir": "/tmp/out",
        "is_windows": true,
        "archive_size": 300_000_000u64,
        "max_archive_bytes": 524_288_000i64,
        "max_members": 10_000i64,
        "max_file_bytes": 524_288_000i64,
        "max_total_bytes": 1_073_741_824i64,
        "max_ratio": 100.0,
        "max_ratio_text": "100",
        "referenced_paths": ["Data/Extracts/used.hyper", "data/extracts/USED2.hyper"],
        "entries": entries,
    }));
    assert_eq!(members_resp["status"], "ok");
    assert_eq!(members_resp["plan"].as_array().unwrap().len(), 2);
    assert_eq!(members_resp["total_uncompressed_size"], 600_001_000u64);

    let per_file_fail = call(json!({
        "protocol": PROTOCOL,
        "op": "plan_selective_members",
        "output_dir": "/tmp/out",
        "is_windows": true,
        "archive_size": 300_000_000u64,
        "max_archive_bytes": 524_288_000i64,
        "max_members": 10_000i64,
        "max_file_bytes": 300_000_000i64,
        "max_total_bytes": 1_073_741_824i64,
        "max_ratio": 100.0,
        "max_ratio_text": "100",
        "referenced_paths": ["Data/Extracts/used.hyper"],
        "entries": entries,
    }));
    assert_eq!(per_file_fail["status"], "oracle_error");
    assert_eq!(per_file_fail["class"], "ValueError");

    let total_fail = call(json!({
        "protocol": PROTOCOL,
        "op": "plan_selective_members",
        "output_dir": "/tmp/out",
        "is_windows": true,
        "archive_size": 300_000_000u64,
        "max_archive_bytes": 524_288_000i64,
        "max_members": 10_000i64,
        "max_file_bytes": 524_288_000i64,
        "max_total_bytes": 500_000_000i64,
        "max_ratio": 100.0,
        "max_ratio_text": "100",
        "referenced_paths": ["Data/Extracts/used.hyper", "Data/Extracts/used2.hyper"],
        "entries": entries,
    }));
    assert_eq!(total_fail["status"], "oracle_error");
    assert_eq!(total_fail["class"], "ValueError");
}

#[test]
fn selective_rejects_zip_bomb_and_zip_slip() {
    let bomb = call(json!({
        "protocol": PROTOCOL,
        "op": "plan_selective_members",
        "output_dir": "/tmp/out",
        "is_windows": false,
        "archive_size": 100_000u64,
        "max_archive_bytes": 524_288_000i64,
        "max_members": 10_000i64,
        "max_file_bytes": 524_288_000i64,
        "max_total_bytes": 1_073_741_824i64,
        "max_ratio": 50.0,
        "max_ratio_text": "50",
        "referenced_paths": ["Data/bomb.hyper"],
        "entries": [
            {"filename": "book.twb", "external_attr": 0, "file_size": 500, "compress_size": 200, "is_dir": false},
            {"filename": "Data/bomb.hyper", "external_attr": 0, "file_size": 10_000_000u64, "compress_size": 1000u64, "is_dir": false}
        ],
    }));
    assert_eq!(bomb["status"], "oracle_error");
    assert_eq!(bomb["class"], "ValueError");
    assert!(bomb["message"].as_str().unwrap().contains("Zip Bomb"));

    let slip = call(json!({
        "protocol": PROTOCOL,
        "op": "plan_selective_twb",
        "output_dir": "/tmp/out",
        "is_windows": false,
        "archive_size": 1000u64,
        "max_archive_bytes": 524_288_000i64,
        "max_members": 10_000i64,
        "max_twb_bytes": 67_108_864i64,
        "max_file_bytes": 524_288_000i64,
        "max_total_bytes": 1_073_741_824i64,
        "max_ratio": 100.0,
        "max_ratio_text": "100",
        "entries": [
            {"filename": "book.twb", "external_attr": 0, "file_size": 500, "compress_size": 200, "is_dir": false},
            {"filename": "../escape.hyper", "external_attr": 0, "file_size": 10, "compress_size": 10, "is_dir": false}
        ],
    }));
    assert_eq!(slip["status"], "oracle_error");
    assert_eq!(slip["class"], "ValueError");
    assert!(slip["message"].as_str().unwrap().contains("Zip Slip"));
}
