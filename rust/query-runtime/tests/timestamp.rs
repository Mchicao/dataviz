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
fn text_to_timestamp_checks_the_calendar_and_preserves_the_clock() {
    let input = json!({"protocol":1,"op":"execute_query","dataset_name":"log","columns":["at"],"row_format":"compact",
        "rows":[["2020-12-09 13:02:01"],[" 09-Dec, 2020 "],["12/31/2020"],["03/04/2020"],[""],["2021-02-29"],["1900-03-01"],["1900-02-28"]],
        "query":{"from_datasource":"log","select":[{"expression":{"kind":"func","name":"parse_datetime","children":[{"kind":"field_ref","name":"at"},{"kind":"literal","value":{"type":"string","value":"auto"}}]},"alias":"parsed"}],"filters":[],"group_by":[],"sort_by":[],"limit":null},
        "calculated_fields":{},"metrics":{},"parameters":{}});
    let request = parse_request(&serde_json::to_vec(&input).unwrap()).unwrap();
    let (_, rows) = execute_request(&request).unwrap();
    let values: Vec<_> = rows
        .iter()
        .map(|row| encode_tagged_scalar(&row[0]).unwrap()["value"].clone())
        .collect();
    assert_eq!(
        json!(values),
        json!([
            "2020-12-09T13:02:01",
            "2020-12-09T00:00:00",
            "2020-12-31T00:00:00",
            null,
            null,
            null,
            "1900-03-01T00:00:00",
            null
        ])
    );
    let mut strict = input;
    let args = &mut strict["query"]["select"][0]["expression"]["children"];
    args[1]["value"]["value"] = json!("dd-MMM, yyyy");
    let request = parse_request(&serde_json::to_vec(&strict).unwrap()).unwrap();
    let (_, rows) = execute_request(&request).unwrap();
    assert!(rows[1][0].is_null());
    let args = strict["query"]["select"][0]["expression"]["children"]
        .as_array_mut()
        .unwrap();
    args.push(args[1].clone());
    let request = parse_request(&serde_json::to_vec(&strict).unwrap()).unwrap();
    assert!(execute_request(&request).is_err());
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

fn kept_by(op: &str, values: &[&str]) -> Result<Vec<String>, String> {
    let at = |raw: &str| json!({"type":"timestamp","value":raw});
    let values: Vec<_> = values
        .iter()
        .map(|raw| json!({"type":"string","value":raw}))
        .collect();
    let field = |name: &str| json!({"kind":"field_ref","name":name});
    let request = json!({
        "protocol":1,"op":"execute_query","dataset_name":"log","columns":["at","n"],"row_format":"compact",
        "rows":[[at("2024-04-29T23:30:00+00:00"),1],[at("2024-04-30T00:00:00+00:00"),2],
            [at("2024-04-30T23:30:00+00:00"),3],[at("2024-05-01T02:00:00+02:00"),4],[null,5]],
        "query":{"from_datasource":"log","select":[{"expression":field("n"),"alias":"n"}],
            "filters":[{"op":op,"expression":field("at"),"values":values}],"group_by":[],"sort_by":[],"limit":null},
        "calculated_fields":{},"metrics":{},"parameters":{}
    });
    let request = parse_request(&serde_json::to_vec(&request).unwrap())
        .map_err(|error| format!("{error:?}"))?;
    let (_, rows) = execute_request(&request).map_err(|error| format!("{error:?}"))?;
    Ok(rows
        .iter()
        .map(|row| row[0].to_python_string().unwrap())
        .collect())
}

#[test]
fn filters_on_a_zoned_timestamp_compare_instants_or_refuse() {
    let moment = "2024-04-30T02:00:00+02:00";
    let answered: [(&str, &[&str], &[&str]); 12] = [
        ("gte", &["2024-04-30"], &["2", "3", "4"]),
        ("lt", &["2024-05-01"], &["1", "2", "3"]),
        ("eq", &[moment], &["2"]),
        ("ne", &[moment], &["1", "3", "4", "5"]),
        ("in", &[moment], &["2"]),
        ("not_in", &[moment], &["1", "3", "4", "5"]),
        ("gt", &[moment], &["3", "4"]),
        ("gte", &[moment], &["2", "3", "4"]),
        ("lt", &[moment], &["1"]),
        ("lte", &[moment], &["1", "2"]),
        ("between", &[moment, "2024-04-30T23:30:00Z"], &["2", "3"]),
        ("is_null", &[], &["5"]),
    ];
    for (op, values, rows) in answered {
        assert_eq!(kept_by(op, values).unwrap(), rows, "{op} {values:?}");
    }
    let refused = |op: &str, values: &[&str]| {
        let error = kept_by(op, values).unwrap_err();
        assert!(error.contains("Unsupported"), "{op} {values:?} {error}");
    };
    for op in ["eq", "ne", "in", "not_in", "gt", "lte"] {
        refused(op, &["2024-04-30"]);
    }
    for op in ["eq", "ne", "in", "not_in", "gt", "gte", "lt", "lte"] {
        refused(op, &["2024-04-30T00:00:00"]);
        refused(op, &["soon"]);
    }
    refused("in", &[moment, "2024-04-30"]);
    refused("between", &["2024-04-29", "2024-04-30"]);
    refused("between", &["2024-06-01T00:00:00Z", "2024-06-02"]);
}
