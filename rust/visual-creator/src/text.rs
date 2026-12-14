pub use dataviz_pycompat::{casefold, py_lower as lower};

pub fn strip_brackets(s: &str) -> String {
    s.replace(['[', ']'], "")
}

pub fn quote_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
