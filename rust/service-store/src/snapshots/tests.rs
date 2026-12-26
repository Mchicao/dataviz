use super::*;

fn raw() -> Value {
    json!({
        "tenant_id": "tenant-a",
        "datasource": "ventas ñ",
        "schema": [
            {"name": "id", "physical_type": "int64", "nullable": false},
            {"name": "monto", "physical_type": "decimal", "nullable": true, "precision": 18, "scale": 2},
            {"name": "cuando", "physical_type": "timestamp", "nullable": true, "time_unit": "us", "timezone": "UTC"},
        ],
        "logical_content_sha256": "a".repeat(64),
        "files": [
            {"reference": "objects/a", "sha256": "a".repeat(64), "bytes": 10, "rows": 2},
            {"reference": "objects/b", "sha256": "b".repeat(64), "bytes": 20, "rows": 3},
        ],
        "total_rows": 5,
        "provenance_references": ["src"],
    })
}

fn rejection(change: impl FnOnce(&mut Value)) -> String {
    let mut manifest = raw();
    change(&mut manifest);
    match DatasetManifest::from_value(&manifest) {
        Ok(_) => "OK".to_owned(),
        Err(error) => error.message,
    }
}

#[test]
fn manifest_digest_matches_python() {
    let manifest = DatasetManifest::from_value(&raw()).unwrap();
    assert_eq!(
        manifest.sha256().unwrap(),
        "28988491d0813a8afeaf3a8e65ba62a33ec2908cba451bf32c43a5d56aefd24f"
    );
}

type Edit = (&'static str, fn(&mut Value));

#[test]
fn inconsistent_manifests_are_rejected() {
    let cases: [Edit; 7] = [
        ("Dataset manifest row count mismatch", |raw| {
            raw["total_rows"] = json!(6);
        }),
        ("Invalid decimal precision/scale", |raw| {
            raw["schema"][1]["scale"] = json!(19);
        }),
        ("Only decimal fields declare precision/scale", |raw| {
            raw["schema"][0]["precision"] = json!(4);
        }),
        ("Invalid timestamp semantics", |raw| {
            raw["schema"][2]["timezone"] = json!("CET");
        }),
        ("Duplicate physical field", |raw| {
            raw["schema"][1]["name"] = json!("id");
        }),
        ("Expected lowercase SHA-256", |raw| {
            raw["files"][0]["sha256"] = json!("A".repeat(64));
        }),
        ("Unsupported dataset manifest version/encoding", |raw| {
            raw["format_version"] = json!(2);
        }),
    ];
    for (expected, change) in cases {
        assert_eq!(rejection(change), expected);
    }
}

#[test]
fn binding_digest_matches_python_and_ignores_insertion_order() {
    let item = PreparedSnapshot {
        manifest: DatasetManifest::from_value(&raw()).unwrap(),
        manifest_sha256: "a".repeat(64),
        manifest_key: "key".to_owned(),
        dataset_name: "Ventas ñ".to_owned(),
    };
    let prepared =
        PreparedSnapshots::from([("b".to_owned(), item.clone()), ("a".to_owned(), item)]);
    assert_eq!(
        snapshot_binding_digest(&prepared).unwrap(),
        "0dac8909d7c3aa966fc2cd16dd79c5b924e012ec19e337bf5bd4a511cb8be18e"
    );
    assert_eq!(
        snapshot_binding_digest(&PreparedSnapshots::new()).unwrap(),
        sha256_hex(b"[]")
    );
}

#[test]
fn snapshot_prefixes_accept_only_safe_tenants() {
    assert_eq!(
        snapshot_prefix("tenant-a").unwrap(),
        "tenants/tenant-a/datasets"
    );
    for invalid in ["", "../x", "a/b", "ñ"] {
        assert!(snapshot_prefix(invalid).is_err(), "{invalid}");
    }
}
