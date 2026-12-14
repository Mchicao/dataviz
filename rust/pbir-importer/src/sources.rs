use crate::Result;
use crate::tmdl::is_py_space;
use serde_json::{Value, json};

const EXTERNAL: &[&str] = &[
    "AnalysisServices.Database",
    "AnalysisServices.Databases",
    "File.Contents",
    "Folder.Contents",
    "Folder.Files",
    "IBM.Db2.Database",
    "MySQL.Database",
    "Odbc.DataSource",
    "Odbc.Query",
    "OleDb.DataSource",
    "OleDb.Query",
    "Oracle.Database",
    "PostgreSQL.Database",
    "Salesforce.Data",
    "SharePoint.Contents",
    "SharePoint.Files",
    "SharePoint.Tables",
    "Snowflake.Databases",
    "Sql.Database",
    "Sql.Databases",
    "Teradata.Database",
    "Value.NativeQuery",
    "Web.Contents",
    "WebAction.Request",
];

const NON_CONNECTION_KINDS: &[&str] = &[
    "m",
    "calculated",
    "calculationgroup",
    "entity",
    "policyrange",
    "",
];

pub(crate) fn reject_sensitive(text: &str) -> Result<()> {
    let low = text.to_ascii_lowercase();
    if [
        "password",
        "passwd",
        "pwd=",
        "secret",
        "token",
        "api_key",
        "apikey",
        "authorization",
        "credential",
        "sig=",
        "signature",
        "://",
    ]
    .iter()
    .any(|s| low.contains(s))
    {
        return Err("Potential credential or URL input rejected: sanitizer parity is outside this experimental slice".into());
    }
    Ok(())
}

fn text_literal(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut index = 1;
    let mut fallback = None;
    while index < bytes.len() {
        if bytes[index] != b'"' {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && bytes[index] == b'"' {
            index += 1;
        }
        if (index - start) % 2 == 1 {
            return Some(index);
        }
        fallback = Some(index - 1);
    }
    fallback
}

fn comment(s: &str) -> Option<usize> {
    if let Some(rest) = s.strip_prefix("//") {
        return Some(
            2 + rest
                .find(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
                .unwrap_or(rest.len()),
        );
    }
    let rest = s.strip_prefix("/*")?;
    Some(2 + rest.find("*/").map_or(rest.len(), |end| end + 2))
}

fn trivia(s: &str) -> usize {
    let mut position = 0;
    loop {
        let rest = &s[position..];
        if let Some(c) = rest.chars().next().filter(|c| is_py_space(*c)) {
            position += c.len_utf8();
        } else if let Some(length) = comment(rest) {
            position += length;
        } else {
            return position;
        }
    }
}

fn call_at(s: &str) -> Option<(&'static str, usize)> {
    EXTERNAL.iter().find_map(|function| {
        let after = s.strip_prefix(function)?;
        let gap = trivia(after);
        after[gap..]
            .starts_with('(')
            .then_some((*function, function.len() + gap + 1))
    })
}

fn connection_calls(m: &str) -> Result<Vec<(&'static str, usize)>> {
    let mut calls = Vec::new();
    let mut position = 0;
    while position < m.len() {
        let rest = &m[position..];
        if let Some(length) = text_literal(rest).or_else(|| comment(rest)) {
            position += length;
            continue;
        }
        if let Some((function, length)) = call_at(rest) {
            let mut previous = m[..position].chars().rev();
            match (previous.next(), previous.next()) {
                (Some(c), _) if !c.is_ascii() => {
                    return Err("Non-ASCII M identifier boundary is outside the Rust import".into());
                }
                (Some(c), _) if c.is_ascii_alphanumeric() || c == '_' => {}
                (Some('.'), second) if second != Some('.') => {}
                _ => calls.push((function, position + length)),
            }
            position += length;
            continue;
        }
        position += rest.chars().next().map_or(1, char::len_utf8);
    }
    Ok(calls)
}

fn string_arguments(function: &str, m: &str, count: usize) -> Result<Vec<String>> {
    let Some((_, mut position)) = connection_calls(m)?
        .into_iter()
        .find(|(name, _)| *name == function)
    else {
        return Ok(Vec::new());
    };
    let mut values = Vec::new();
    while values.len() < count {
        let start = position + trivia(&m[position..]);
        let Some(length) = text_literal(&m[start..]) else {
            break;
        };
        let separator = start + length + trivia(&m[start + length..]);
        let next = m[separator..].chars().next();
        if !matches!(next, Some(',' | ')')) {
            break;
        }
        values.push(m[start + 1..start + length - 1].replace("\"\"", "\""));
        if next != Some(',') {
            break;
        }
        position = separator + 1;
    }
    Ok(values)
}

fn connection_ref(function: &str, m: &str) -> Result<Value> {
    if ["Sql.Database", "PostgreSQL.Database"].contains(&function) {
        let args = string_arguments(function, m, 2)?;
        let Some(server) = args.first() else {
            return Ok(Value::Null);
        };
        let mut reference = json!({"server": server});
        if let Some(database) = args.get(1) {
            reference["database"] = json!(database);
        }
        return Ok(reference);
    }
    let label = match function {
        "Web.Contents" | "WebAction.Request" | "SharePoint.Contents" | "SharePoint.Files" => "url",
        "File.Contents" => "path",
        _ => "ref",
    };
    Ok(string_arguments(function, m, 1)?
        .first()
        .map_or(Value::Null, |value| json!({label: value})))
}

fn file_connector(m: &str) -> Result<Option<&'static str>> {
    let args = string_arguments("File.Contents", m, 1)?;
    let Some(path) = args.first() else {
        return Ok(None);
    };
    let normalized = path.replace('\\', "/");
    let file = normalized
        .split('/')
        .rfind(|part| !part.is_empty() && *part != ".")
        .unwrap_or("")
        .trim_start_matches('.');
    let suffix = file.rfind('.').map_or("", |index| &file[index..]);
    if !suffix.is_ascii() {
        return Err("Non-ASCII file suffix is outside the Rust import".into());
    }
    Ok(match suffix.to_ascii_lowercase().as_str() {
        ".csv" => Some("csv"),
        ".parquet" => Some("parquet"),
        _ => None,
    })
}

fn connector(functions: &[&str], m: &str) -> Result<Option<&'static str>> {
    for function in functions {
        match *function {
            "Sql.Database" | "Sql.Databases" => return Ok(Some("sqlserver")),
            "PostgreSQL.Database" => return Ok(Some("postgresql")),
            "Web.Contents" | "WebAction.Request" => return Ok(Some("http")),
            "File.Contents" => return file_connector(m),
            _ => {}
        }
    }
    Ok(None)
}

pub(crate) fn classify(name: &str, table: &str, source_kind: &str, m: &str) -> Result<Value> {
    reject_sensitive(m)?;
    let kind = source_kind.trim_matches(is_py_space);
    let lower = kind.to_lowercase();
    let mut functions: Vec<&str> = Vec::new();
    if lower == "m" {
        for (function, _) in connection_calls(m)? {
            if !functions.contains(&function) {
                functions.push(function);
            }
        }
    }
    let requires = (!kind.is_empty() && !NON_CONNECTION_KINDS.contains(&lower.as_str()))
        || !functions.is_empty();
    let connector = if functions.is_empty() {
        None
    } else {
        connector(&functions, m)?
    };
    let connection_ref = match functions.iter().find(|f| **f != "Value.NativeQuery") {
        Some(function) => connection_ref(function, m)?,
        None => Value::Null,
    };
    Ok(
        json!({"datasource":format!("{table}/{name}"),"element":"partition","table":table,"kind":kind,
        "requires_connection":requires,"connection_functions":functions,"native_query":functions.contains(&"Value.NativeQuery"),
        "connection_ref":connection_ref,"connector_id":if requires {connector} else {None},"connector_contract_version":if requires {connector.map(|_|"1.2.0")} else {None},
        "source_support":if !requires {"not_applicable"} else if connector.is_some() {"recognized"} else {"unsupported"},
        "connection_state":if !requires {"declared"} else if connector.is_some() {"pending_connection"} else {"unsupported"},
        "manual_review_required":requires,"manual_review_cause":if !requires {None} else if connector.is_some() {Some("credentials_not_available")} else {Some("unsupported_source_type")},
        "status":if requires {"pending_credentials"} else {"declared"},"cause":if requires {Some("credentials_not_available")} else {None}}),
    )
}
