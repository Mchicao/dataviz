use dataviz_query_runtime::engine::execute_request;
use dataviz_query_runtime::protocol::parse_request;
use dataviz_query_runtime::scalar::Scalar;
use num_bigint::BigInt;
use serde_json::json;

#[test]
fn compact_rows_accept_native_and_tagged_scalars() {
    let request = json!({
        "protocol": 1,
        "op": "execute_query",
        "dataset_name": "sales",
        "columns": ["region", "active", "amount", "price", "note"],
        "row_format": "compact",
        "rows": [
            ["east", true, 10, {"type": "decimal", "value": "12.50"}, null],
            ["east", true, 20, {"type": "decimal", "value": "7.50"}, "ok"],
            ["west", false, -5, {"type": "decimal", "value": "1.00"}, null]
        ],
        "query": {
            "from_datasource": "sales",
            "select": [
                {"expression": {"kind": "field_ref", "name": "region"}, "alias": "region"},
                {"expression": {"kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "amount"}]}, "alias": "total"}
            ],
            "filters": [],
            "group_by": [{"kind": "field_ref", "name": "region"}],
            "sort_by": [{"expression": {"kind": "field_ref", "name": "region"}, "direction": "asc"}],
            "limit": null
        },
        "calculated_fields": {},
        "metrics": {},
        "parameters": {}
    });
    let req = parse_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let (columns, rows) = execute_request(&req).unwrap();
    assert_eq!(columns, vec!["region", "total"]);
    assert_eq!(
        rows,
        vec![
            vec![Scalar::String("east".into()), Scalar::Int(BigInt::from(30))],
            vec![Scalar::String("west".into()), Scalar::Int(BigInt::from(-5))]
        ]
    );
}

#[test]
fn default_tagged_format_still_rejects_bare_scalars() {
    let request = json!({
        "protocol": 1,
        "op": "execute_query",
        "dataset_name": "sales",
        "columns": ["region"],
        "rows": [["east"]],
        "query": {
            "from_datasource": "sales",
            "select": [{"expression": {"kind": "field_ref", "name": "region"}, "alias": "region"}],
            "filters": [],
            "group_by": [],
            "sort_by": [],
            "limit": null
        },
        "calculated_fields": {},
        "metrics": {},
        "parameters": {}
    });
    assert!(parse_request(&serde_json::to_vec(&request).unwrap()).is_err());
}
