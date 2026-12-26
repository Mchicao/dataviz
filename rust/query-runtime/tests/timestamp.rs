use dataviz_query_runtime::engine::execute_request;
use dataviz_query_runtime::protocol::parse_request;
use dataviz_query_runtime::scalar::{cmp_scalars, encode_tagged_scalar, parse_tagged_scalar};
use serde_json::json;
use std::cmp::Ordering;

#[test]
fn timestamp_keys_and_values_preserve_nanoseconds() -> Result<(), &'static str> {
    let parse =
        |raw: &str| parse_tagged_scalar(&json!({"type":"timestamp","value":raw}), 64, false);
    let day = parse("2017-11-08T00:00:00")?;
    assert_eq!(encode_tagged_scalar(&day)?["value"], "2017-11-08T00:00:00");
    for offset in ["", "+00:00"] {
        let first = format!("2017-11-08T00:00:00.000000001{offset}");
        let last = format!("2017-11-08T00:00:00.000000002{offset}");
        let (a, b) = (parse(&first)?, parse(&last)?);
        assert_ne!(a.canonical_key(), b.canonical_key());
        assert_eq!(cmp_scalars(&a, &b)?, Ordering::Less);
        assert_eq!(encode_tagged_scalar(&a)?["value"], first);
        assert_eq!(a.to_python_string()?, first.replace('T', " "));
    }
    assert!(parse("not a timestamp").is_err());
    assert!(parse("2017-11-08T00:00:00.0000000001").is_err());
    Ok(())
}

fn time_parts(cell: serde_json::Value) -> Result<Vec<serde_json::Value>, String> {
    let part = |name: &str| json!({"expression":{"kind":"func","name":name,"children":[{"kind":"field_ref","name":"at"}]},"alias":name});
    let request = json!({
        "protocol":1,"op":"execute_query","dataset_name":"log","columns":["at"],"rows":[[cell]],
        "query":{"from_datasource":"log","select":[part("hour"),part("minute"),part("second")],"filters":[],"group_by":[],"sort_by":[],"limit":null},
        "calculated_fields":{},"metrics":{},"parameters":{}
    });
    let request = parse_request(&serde_json::to_vec(&request).unwrap())
        .map_err(|error| format!("{error:?}"))?;
    let (_, rows) = execute_request(&request).map_err(|error| format!("{error:?}"))?;
    Ok(rows[0]
        .iter()
        .map(|value| encode_tagged_scalar(value).unwrap())
        .collect())
}

#[test]
fn time_parts_of_a_timestamp_are_integers() {
    for offset in ["", "+02:00"] {
        let at = format!("2017-11-08T23:07:59.5{offset}");
        assert_eq!(
            time_parts(json!({"type":"timestamp","value":at})).unwrap(),
            [23, 7, 59].map(|part| json!({"type":"int","value":part.to_string()}))
        );
    }
    assert!(
        time_parts(json!({"type":"date","value":"2017-11-08"}))
            .unwrap_err()
            .contains("time part requires a datetime")
    );
}
