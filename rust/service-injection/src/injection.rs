use dataviz_pycompat::{is_space, py_isalnum, strip};

use regex::{NoExpand, Regex};
use std::sync::LazyLock;

const WS: &str = r"\p{White_Space}\x{1c}-\x{1f}";

fn compile(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static injection pattern is valid")
}

static SQL_DESTRUCTIVE_RE: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?i)\b(DROP[{WS}]+(TABLE|DATABASE|SCHEMA|VIEW|PROCEDURE)|TRUNCATE[{WS}]+TABLE|ALTER[{WS}]+(TABLE|DATABASE|SCHEMA)|EXEC[{WS}]*\(|XP_CMDSHELL)\b"
    ))
});

static SQL_STACKED_RE: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r";[{WS}]*(?:\b(?:DROP|DELETE|UPDATE|INSERT|CREATE|ALTER|TRUNCATE|EXEC)\b)"
    ))
});

static SQL_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r#"--[^\r\n]*|/\*[^*]*\*+(?:[^/*][^*]*\*+)*/|'(?:''|[^'])*'|"(?:""|[^"])*"|\x60(?:\x60\x60|[^\x60])*\x60|\[(?:\]\]|[^\]])*\]|\w+|[^{WS}]"#
    ))
});

static SQL_WRITE_WORD: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"(?i)\A(?:insert|update|delete|create|merge|grant|revoke|into|call|copy|set|execute|lock|attach|detach|pragma)\z",
    )
});

const DESTRUCTIVE_SQL: &str = "Destructive SQL commands (DROP/TRUNCATE/ALTER/EXEC) are forbidden.";
const WRITE_SQL: &str =
    "Write operations (INSERT/UPDATE/DELETE/CREATE) are forbidden in read-only mode.";
const STACKED_SQL: &str = "Multi-statement stacked SQL queries are forbidden.";
const UNSUPPORTED_SQL: &str = "SQL query is not a supported read-only statement.";

static XSS_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?is)<[{WS}]*(script|iframe|object|embed|applet|form|link|style|meta|svg|img|body|input|button|a)\b[^>]*>"
    ))
});

static XSS_EVENT_RE: LazyLock<Regex> =
    LazyLock::new(|| compile(&format!(r#"(?i)\bon[a-z]+[{WS}]*=[{WS}]*["']?[^"'>{WS}]+"#)));

static XSS_URI_RE: LazyLock<Regex> = LazyLock::new(|| {
    compile(&format!(
        r"(?i)(j[{WS}]*a[{WS}]*v[{WS}]*a[{WS}]*s[{WS}]*c[{WS}]*r[{WS}]*i[{WS}]*p[{WS}]*t|v[{WS}]*b[{WS}]*s[{WS}]*c[{WS}]*r[{WS}]*i[{WS}]*p[{WS}]*t|data[{WS}]*:[{WS}]*text/html)[{WS}]*:"
    ))
});

fn validate_read_only(sql: &str) -> Result<(), &'static str> {
    let mut query_started = false;
    let mut select_depth = None;
    let mut terminated = false;
    let mut depth = 0usize;
    for token in SQL_TOKEN.find_iter(sql) {
        let word = token.as_str();
        if let Some(comment) = word.strip_prefix("/*") {
            let left = sql[..token.start()].chars().next_back();
            let right = sql[token.end()..].chars().next();
            let identifier_char = |ch: char| py_isalnum(ch) || ch == '_';
            if comment.starts_with(['!', '+'])
                || comment.starts_with("M!")
                || comment.starts_with("m!")
                || comment.contains("/*")
                || (left.is_some_and(identifier_char) && right.is_some_and(identifier_char))
            {
                return Err(UNSUPPORTED_SQL);
            }
            continue;
        }
        if let Some(comment) = word.strip_prefix("--") {
            if comment.chars().next().is_some_and(|ch| !is_space(ch)) {
                return Err(UNSUPPORTED_SQL);
            }
            continue;
        }
        if terminated {
            return Err(STACKED_SQL);
        }
        match word {
            "(" => depth += 1,
            ")" if depth > 0 => depth -= 1,
            ";" if depth == 0 => terminated = true,
            "/" if sql[token.end()..].starts_with('*') => return Err(UNSUPPORTED_SQL),
            ")" | ";" | "'" | "\"" | "\x60" | "[" | "]" | "#" | "\\" => {
                return Err(UNSUPPORTED_SQL);
            }
            _ if word.starts_with(['\'', '"', '\x60', '[']) => {
                if word.contains('\\') {
                    return Err(UNSUPPORTED_SQL);
                }
            }
            _ if ["drop", "truncate", "alter", "exec", "xp_cmdshell"]
                .iter()
                .any(|keyword| word.eq_ignore_ascii_case(keyword)) =>
            {
                return Err(DESTRUCTIVE_SQL);
            }
            _ if SQL_WRITE_WORD.is_match(word) => return Err(WRITE_SQL),
            _ if word.eq_ignore_ascii_case("select") => {
                query_started = true;
                if select_depth == Some(depth) {
                    select_depth = None;
                }
            }
            _ if !query_started => {
                if !word.eq_ignore_ascii_case("with") {
                    return Err(UNSUPPORTED_SQL);
                }
                query_started = true;
                select_depth = Some(depth);
            }
            _ => {}
        }
    }
    if depth != 0 || !query_started || select_depth.is_some() {
        return Err(UNSUPPORTED_SQL);
    }
    Ok(())
}

pub fn validate_sql_query(sql: Option<&str>, allow_write: bool) -> Result<String, &'static str> {
    let Some(raw) = sql else {
        return Err("SQL query must not be empty.");
    };
    let cleaned = strip(raw);
    if cleaned.is_empty() {
        return Err("SQL query must not be empty.");
    }
    if cleaned.contains('\0') {
        return Err("Null bytes in SQL query are forbidden.");
    }
    if !allow_write {
        validate_read_only(cleaned)?;
    } else {
        if SQL_DESTRUCTIVE_RE.is_match(cleaned) {
            return Err(DESTRUCTIVE_SQL);
        }
        if SQL_STACKED_RE.is_match(cleaned) {
            return Err(STACKED_SQL);
        }
    }
    Ok(cleaned.to_owned())
}

pub fn validate_dax_query(dax: Option<&str>) -> Result<String, &'static str> {
    let Some(raw) = dax else {
        return Err("DAX expression must not be empty.");
    };
    let cleaned = strip(raw);
    if cleaned.is_empty() {
        return Err("DAX expression must not be empty.");
    }
    if cleaned.contains('\0') {
        return Err("Null bytes in DAX query are forbidden.");
    }
    Ok(cleaned.to_owned())
}

pub fn sanitize_html(html: Option<&str>) -> Result<String, &'static str> {
    let Some(raw) = html else {
        return Ok(String::new());
    };
    if raw.contains('\0') {
        return Err("Null bytes in HTML payload are forbidden.");
    }
    let mut sanitized = raw.to_owned();
    for _ in 0..16 {
        let step1 = XSS_TAG_RE.replace_all(&sanitized, NoExpand(""));
        let step2 = XSS_EVENT_RE.replace_all(&step1, NoExpand(""));
        let step3 = XSS_URI_RE.replace_all(&step2, NoExpand("forbidden-uri:"));
        if step3 == sanitized {
            return Ok(sanitized);
        }
        sanitized = step3.into_owned();
    }
    Err("HTML payload exceeds the sanitization pass limit.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_sql_requires_one_query_without_mutating_commands() {
        for sql in [
            "UPDATE \"users\" SET active = 0",
            "UPDATE /* change */ users SET active = 0",
            "SEL/**/ECT 1",
            "WITH changed AS (UPDATE users SET active = 0 RETURNING id) SELECT * FROM changed",
            "WITH changed AS (INSERT INTO users VALUES (1) RETURNING id) SELECT * FROM changed",
            "TRUNCATE users",
            "ALTER TABLE users ADD status INT",
            "GRANT SELECT ON users TO reader",
            "CREATE TEMP TABLE users (id INT)",
            "SELECT id INTO archive FROM users",
            "WITH changed AS (DELETE FROM users RETURNING id) SELECT * FROM changed",
            "SELECT 1; CALL refresh()",
            "SELECT 1; COPY users TO 'archive'",
            "SELECT 1; SET timezone = 'UTC'",
        ] {
            assert!(validate_sql_query(Some(sql), false).is_err(), "{sql}");
        }
        for sql in [
            "SELECT 'UPDATE; users' FROM \"delete\";",
            "WITH visible AS (SELECT 1) SELECT * FROM visible",
            "SELECT REPLACE('old', 'old', 'new')",
            "SELECT /* display */ 1; -- end",
        ] {
            assert_eq!(validate_sql_query(Some(sql), false).as_deref(), Ok(sql));
        }
    }

    #[test]
    fn removing_tags_can_require_multiple_sanitization_passes() {
        let input = "<scr<script>ipt>text</script><p>safe</p>";
        let sanitized = sanitize_html(Some(input)).unwrap();
        assert_eq!(sanitized, "text</script><p>safe</p>");
        assert_eq!(sanitize_html(Some(&sanitized)).unwrap(), sanitized);
    }
}

#[test]
fn read_only_query_preserves_quoted_unicode_and_python_strip() {
    let sql = "\x1cSELECT 'ʕΣ \u{16ebb} \u{11de0}'\x1f";
    assert_eq!(
        validate_sql_query(Some(sql), false).as_deref(),
        Ok("SELECT 'ʕΣ \u{16ebb} \u{11de0}'"),
    );
}
