use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub expression: String,
    pub max_rows: usize,
    pub fields: HashSet<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Response {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

fn series(expression: &str, limit: usize) -> Option<Vec<Vec<Value>>> {
    let captures = Regex::new(
        r"(?i)^GENERATESERIES\s*\(\s*([+-]?\d+)\s*,\s*([+-]?\d+)\s*(?:,\s*([+]?\d+)\s*)?\)$",
    )
    .ok()?
    .captures(expression)?;
    let start = captures[1].parse::<i64>().ok()?;
    let end = captures[2].parse::<i64>().ok()?;
    let step = captures
        .get(3)
        .map_or("1", |v| v.as_str())
        .parse::<i64>()
        .ok()?;
    if step <= 0 || start.unsigned_abs() > 1 << 53 || end.unsigned_abs() > 1 << 53 {
        return None;
    }
    let count = if start > end {
        0
    } else {
        (end - start) / step + 1
    };
    if usize::try_from(count).ok()? > limit {
        return None;
    }
    Some(
        (0..count)
            .map(|i| vec![Value::from(start + i * step)])
            .collect(),
    )
}

fn constructor(req: &Request, expression: &str, limit: usize) -> Option<Vec<Vec<Value>>> {
    let scalar = Regex::new(r#"(?i)^(?:"((?:[^"]|"")*)"|([+-]?\d+)|NAMEOF\s*\(\s*'((?:[^']|'')+)'\[((?:[^\]]|\]\])+)\]\s*\))"#).ok()?;
    let mut rest = expression.strip_prefix('{')?.strip_suffix('}')?.trim();
    let tuples = rest.starts_with('(');
    let mut rows: Vec<Vec<Value>> = Vec::new();
    loop {
        if rows.len() >= limit {
            return None;
        }
        if tuples {
            rest = rest.strip_prefix('(')?.trim_start();
        }
        let mut row = Vec::new();
        loop {
            if row.len() >= 256 {
                return None;
            }
            let m = scalar.captures(rest)?;
            let value = if let Some(v) = m.get(1) {
                Value::from(v.as_str().replace("\"\"", "\""))
            } else if let Some(v) = m.get(2) {
                let number = v.as_str().parse::<i64>().ok()?;
                if number.unsigned_abs() > 1 << 53 {
                    return None;
                }
                Value::from(number)
            } else {
                let table = m[3].replace("''", "'");
                let field = m[4].replace("]]", "]");
                if !req.fields.contains(&(table, field)) {
                    return None;
                }
                Value::from(format!("'{}'[{}]", &m[3], &m[4]))
            };
            row.push(value);
            rest = rest[m.get(0)?.end()..].trim_start();
            if !tuples {
                break;
            }
            if let Some(after) = rest.strip_prefix(')') {
                rest = after.trim_start();
                break;
            }
            rest = rest.strip_prefix(',')?.trim_start();
        }
        if let Some(first) = rows.first()
            && (first.len() != row.len()
                || first
                    .iter()
                    .zip(&row)
                    .any(|(a, b)| a.is_string() != b.is_string()))
        {
            return None;
        }
        rows.push(row);
        if rest.is_empty() {
            return Some(rows);
        }
        rest = rest.strip_prefix(',')?.trim_start();
    }
}

pub fn compute_typed(req: &Request) -> Option<Response> {
    if req.expression.len() > 65536 {
        return None;
    }
    let limit = req.max_rows.min(100_000);
    let expression = req.expression.trim();
    let rows = if expression.starts_with('{') {
        constructor(req, expression, limit)?
    } else {
        series(expression, limit)?
    };
    let width = rows.first().map_or(1, Vec::len);
    let columns = if width == 1 {
        vec![String::from("Value")]
    } else {
        (1..=width).map(|i| format!("Value{i}")).collect()
    };
    Some(Response { columns, rows })
}

fn evaluate(bytes: &[u8]) -> Option<Value> {
    let req: Request = serde_json::from_slice(bytes).ok()?;
    let response = compute_typed(&req)?;
    serde_json::to_value(response).ok()
}

pub fn respond(input: &[u8]) -> Vec<u8> {
    evaluate(input)
        .and_then(|v| serde_json::to_vec(&v).ok())
        .unwrap_or_else(|| br#"{"error":"unsupported"}"#.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn run(expr: &str) -> Option<Value> {
        evaluate(
            &serde_json::to_vec(
                &json!({"expression":expr,"fields":[["Sales","Net"]],"max_rows":3}),
            )
            .unwrap(),
        )
    }
    #[test]
    fn bounded_integer_ranges() {
        assert_eq!(
            run("GENERATESERIES(-3, 2, 2)").unwrap()["rows"],
            json!([[-3], [-1], [1]])
        );
        assert_eq!(run("{1}").unwrap()["columns"], json!(["Value"]));
        for s in [
            "GENERATESERIES(1, 5)",
            "GENERATESERIES(0, 1, 0)",
            "{1,}",
            "{1,\"2\"}",
            "{1} + 1",
        ] {
            assert!(run(s).is_none());
        }
    }
    #[test]
    fn parameter_identity() {
        let result = run(r#"{("Value, ""daily""",NAMEOF('Sales'[Net]),0)}"#).unwrap();
        assert_eq!(
            result,
            json!({"columns":["Value1","Value2","Value3"],"rows":[["Value, \"daily\"","'Sales'[Net]",0]]})
        );
        assert!(run("{NAMEOF('Sales'[Missing])}").is_none());
        assert!(run("{(1,2),(3)}").is_none());
    }
}
