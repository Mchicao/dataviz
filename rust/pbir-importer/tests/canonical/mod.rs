use serde_json::Value;

pub fn assert_ast(actual: &Value, case: &Value) {
    let mut expected = case["ast"].clone();
    if !cfg!(windows) {
        let hash = case["posix_hash"].as_str().unwrap();
        expected["provenance"]["artifact_hash"] = hash.into();
        for source in expected["metadata"]["data_sources"].as_array_mut().unwrap() {
            source["provenance"]["artifact_hash"] = hash.into();
        }
    }
    let mut actual = actual.clone();
    actual.sort_all_objects();
    expected.sort_all_objects();
    assert_eq!(
        serde_json::to_string(&actual).unwrap(),
        serde_json::to_string(&expected).unwrap(),
        "{}",
        expected["root"]["name"]
    );
}
