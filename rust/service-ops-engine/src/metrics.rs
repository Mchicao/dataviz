use crate::{INVALID, Result, array, string};
use serde_json::Value;
use std::fmt::Write;

pub fn method(raw: &str) -> String {
    let normalized = raw.to_uppercase();
    match normalized.as_str() {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => normalized,
        _ => "OTHER".into(),
    }
}

pub fn escape(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('"', "\\\"")
}

fn label_pairs(value: &Value) -> Result<Vec<(&str, &str)>> {
    array(value)?
        .iter()
        .map(|pair| {
            let [name, value] = array(pair)? else {
                return Err(INVALID);
            };
            Ok((string(name)?, string(value)?))
        })
        .collect()
}

fn write_labels(output: &mut String, labels: &[(&str, &str)]) {
    if labels.is_empty() {
        return;
    }
    output.push('{');
    for (index, (name, value)) in labels.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        let _ = write!(output, "{name}=\"{}\"", escape(value));
    }
    output.push('}');
}

pub fn labels(value: &Value) -> Result<String> {
    let mut output = String::new();
    write_labels(&mut output, &label_pairs(value)?);
    Ok(output)
}

pub fn number(value: &Value) -> Result<String> {
    let lexical = string(value)?;
    let numeric: f64 = lexical.parse().map_err(|_| INVALID)?;
    if numeric.fract() == 0.0 && numeric.abs() < 9_007_199_254_740_992.0 {
        return Ok((numeric as i64).to_string());
    }
    Ok(lexical.to_owned())
}

pub fn render(value: &Value) -> Result<String> {
    let mut metrics = Vec::new();
    for metric in array(value)? {
        let [name, kind, samples] = array(metric)? else {
            return Err(INVALID);
        };
        metrics.push((string(name)?, string(kind)?, array(samples)?));
    }
    metrics.sort_unstable_by_key(|(name, _, _)| *name);
    let mut output = String::new();
    for (name, kind, samples) in metrics {
        if samples.is_empty() {
            continue;
        }
        let _ = writeln!(output, "# TYPE {name} {kind}");
        let mut ordered = Vec::new();
        for sample in samples {
            let [labels, value] = array(sample)? else {
                return Err(INVALID);
            };
            ordered.push((label_pairs(labels)?, value));
        }
        ordered.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        for (labels, value) in ordered {
            output.push_str(name);
            write_labels(&mut output, &labels);
            let _ = writeln!(output, " {}", number(value)?);
        }
    }
    Ok(output)
}
