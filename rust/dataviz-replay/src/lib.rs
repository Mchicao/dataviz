use serde_json::{Number, Value};

const STACK_BYTES: usize = 64 * 1024 * 1024;
const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

fn as_exact_int(number: &Number) -> Option<i128> {
    if let Some(v) = number.as_u64() {
        return Some(i128::from(v));
    }
    if let Some(v) = number.as_i64() {
        if v == 0 && number.to_string() == "-0" {
            return None;
        }
        return Some(i128::from(v));
    }
    None
}

fn int_equals_f64(int_val: i128, float_val: f64) -> bool {
    if !float_val.is_finite() || float_val.fract() != 0.0 {
        return false;
    }
    if float_val == 0.0 {
        return int_val == 0 && !float_val.is_sign_negative();
    }
    if float_val < (i64::MIN as f64) || float_val >= TWO_POW_64 {
        return false;
    }
    (float_val as i128) == int_val
}

fn same_number(a: &Number, b: &Number) -> bool {
    match (as_exact_int(a), as_exact_int(b)) {
        (Some(x), Some(y)) => x == y,
        (Some(x), None) => b.as_f64().is_some_and(|y| int_equals_f64(x, y)),
        (None, Some(y)) => a.as_f64().is_some_and(|x| int_equals_f64(y, x)),
        (None, None) => {
            a.to_string() == b.to_string()
                || matches!(
                    (a.as_f64(), b.as_f64()),
                    (Some(x), Some(y)) if x.to_bits() == y.to_bits()
                )
        }
    }
}

fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => same_number(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(key, a)| b.get(key).is_some_and(|b| same(a, b)))
        }
        _ => left == right,
    }
}

fn record(line: usize, name: &str, actual: &[u8]) {
    let Some(path) = std::env::var_os("DATAVIZ_REPLAY_OUTPUT") else {
        return;
    };
    let entry = serde_json::json!({
        "line": line,
        "case": name,
        "response": String::from_utf8_lossy(actual),
    });
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, format!("{entry}\n").as_bytes()));
    assert!(written.is_ok(), "changed replay cases could not be written");
}

fn mismatches(cases: &str, run: fn(&[u8]) -> Vec<u8>) -> Vec<String> {
    let mut failures = Vec::new();
    for (index, line) in cases.lines().enumerate() {
        let case: Value = serde_json::from_str(line).unwrap_or_default();
        let (Some(name), Some(request), Some(expected)) = (
            case["case"].as_str(),
            case["request"].as_str(),
            case["response"].as_str(),
        ) else {
            failures.push(format!("line {}: malformed case", index + 1));
            continue;
        };
        let actual = run(request.as_bytes());
        let equal = actual == expected.as_bytes()
            || matches!(
                (serde_json::from_slice(&actual), serde_json::from_str(expected)),
                (Ok(actual), Ok(expected)) if same(&actual, &expected)
            );
        if !equal {
            record(index + 1, name, &actual);
            let actual: String = String::from_utf8_lossy(&actual).chars().take(400).collect();
            let expected: String = expected.chars().take(400).collect();
            failures.push(format!(
                "line {} {name}\n  got  {actual}\n  want {expected}",
                index + 1
            ));
        }
    }
    failures
}

pub fn check(cases: &'static str, run: fn(&[u8]) -> Vec<u8>) {
    let total = cases.lines().count();
    assert!(total > 0, "no recorded cases");
    let failures = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, || mismatches(cases, run))
            .map(|worker| worker.join())
    });
    let Ok(Ok(failures)) = failures else {
        panic!("a recorded case panicked");
    };
    assert!(
        failures.is_empty(),
        "{} of {total} recorded cases changed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn numbers_compare_by_value_and_keys_in_any_order() {
        check(
            r#"{"case":"a","request":"1.50","response":"{\"b\":1.5,\"a\":1}"}"#,
            |request| format!(r#"{{"a":1,"b":{}}}"#, String::from_utf8_lossy(request)).into_bytes(),
        );
    }

    #[test]
    fn equal_large_integers_and_exact_integer_floats_match_in_nested_objects() {
        check(
            r#"{"case":"exact","request":"{\"z\":[9007199254740993,-9007199254740993,9007199254740992.0,18446744073709551615,-9223372036854775808],\"a\":1.50}","response":"{\"a\":1.5,\"z\":[9007199254740993,-9007199254740993,9007199254740992,18446744073709551615,-9223372036854775808]}"}"#,
            <[u8]>::to_vec,
        );
    }

    #[test]
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn a_changed_answer_fails() {
        check(
            r#"{"case":"a","request":"1","response":"2"}"#,
            <[u8]>::to_vec,
        );
    }

    #[test]
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn adjacent_positive_integers_above_2_pow_53_do_not_match() {
        check(
            r#"{"case":"pos_big","request":"{\"nested\":[9007199254740993]}","response":"{\"nested\":[9007199254740992]}"}"#,
            <[u8]>::to_vec,
        );
    }

    #[test]
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn adjacent_negative_integers_beyond_2_pow_53_do_not_match() {
        check(
            r#"{"case":"neg_big","request":"{\"nested\":[-9007199254740993]}","response":"{\"nested\":[-9007199254740992]}"}"#,
            <[u8]>::to_vec,
        );
    }

    #[test]
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn odd_large_integer_does_not_match_rounded_float() {
        check(
            r#"{"case":"int_vs_float","request":"{\"v\":9007199254740993}","response":"{\"v\":9007199254740992.0}"}"#,
            <[u8]>::to_vec,
        );
    }

    #[test]
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn u64_max_boundary_integers_do_not_match() {
        check(
            r#"{"case":"u64_max","request":"{\"v\":18446744073709551615}","response":"{\"v\":18446744073709551614}"}"#,
            <[u8]>::to_vec,
        );
    }

    #[test]
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn signed_zero_remains_distinct_from_positive_zero() {
        check(
            r#"{"case":"neg_zero","request":"{\"v\":-0.0}","response":"{\"v\":0}"}"#,
            <[u8]>::to_vec,
        );
    }
}
