use serde_json::Value;

const STACK_BYTES: usize = 64 * 1024 * 1024;

fn same(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => {
            a.to_string() == b.to_string()
                || matches!((a.as_f64(), b.as_f64()), (Some(a), Some(b)) if a.to_bits() == b.to_bits())
        }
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
    #[should_panic(expected = "1 of 1 recorded cases changed")]
    fn a_changed_answer_fails() {
        check(
            r#"{"case":"a","request":"1","response":"2"}"#,
            <[u8]>::to_vec,
        );
    }
}
