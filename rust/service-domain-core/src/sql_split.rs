use dataviz_pycompat::{py_isalnum, py_isalpha};
use serde_json::{Map, Value, json};

use crate::{Outcome, py_trim, req_str, require_keys};

pub fn split_statements(sql: &str) -> Vec<String> {
    let mut statements: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut depth: usize = 0;
    let bytes = sql.as_bytes();
    let len = sql.len();
    let mut i = 0usize;

    while i < len {
        let rest = &sql[i..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch == '-' && rest.starts_with("--") {
            match rest.find('\n') {
                Some(offset) => i += offset,
                None => i = len,
            }
            continue;
        }
        if ch == '/' && rest.starts_with("/*") {
            match rest[2..].find("*/") {
                Some(offset) => i += 2 + offset + 2,
                None => i = len,
            }
            continue;
        }
        if ch == '\'' {
            let stop = match rest[1..].find('\'') {
                Some(offset) => i + 1 + offset + 1,
                None => len,
            };
            current.push_str(&sql[i..stop]);
            i = stop;
            continue;
        }
        if ch == ';' {
            if depth == 0 {
                statements.push(std::mem::take(&mut current));
            } else {
                current.push(ch);
            }
            i += 1;
            continue;
        }
        if py_isalpha(ch) || ch == '_' {
            let mut j = i + ch.len_utf8();
            while j < len {
                let next_ch = sql[j..].chars().next().unwrap_or('\0');
                if py_isalnum(next_ch) || next_ch == '_' {
                    j += next_ch.len_utf8();
                } else {
                    break;
                }
            }
            let token = &sql[i..j];
            if token.eq_ignore_ascii_case("begin") {
                depth += 1;
            } else if token.eq_ignore_ascii_case("end") && depth > 0 {
                depth -= 1;
            }
            current.push_str(token);
            i = j;
            continue;
        }
        let step = if bytes[i] < 0x80 { 1 } else { ch.len_utf8() };
        current.push_str(&sql[i..i + step]);
        i += step;
    }

    statements.push(current);
    statements
        .into_iter()
        .filter_map(|statement| {
            let trimmed = py_trim(&statement);
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        })
        .collect()
}

pub fn op_knowledge_split_statements(obj: &Map<String, Value>) -> Outcome {
    require_keys(obj, &["protocol", "op", "sql"])?;
    let sql = req_str(obj, "sql")?;
    Ok(json!(split_statements(sql)))
}
